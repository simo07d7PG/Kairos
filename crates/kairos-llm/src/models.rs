//! The models Kairos can talk to, and what each one accepts.
//!
//! One table says, per model, how thinking is requested, which effort levels
//! exist, and which optional features (compaction, refusal fallbacks, tool
//! search, one-hour cache, preserved thinking, mid-conversation system
//! messages, the computer toolset, dynamic web tools) it takes.
//! [`Model::shape`] is the only place that turns those capabilities into
//! request parameters, so a request never carries one the model rejects.
//!
//! The table is the fallback. Where the Models API answers (`GET /v1/models`),
//! [`Catalog::with_api`] overlays what it reports (thinking types, effort
//! levels, compaction, output limit) and adds models the table does not know;
//! the answer is cached on disk by [`refresh_cached`].

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, LazyLock, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Client, LlmError, Message, MessageRequest, Role};

/// Effort levels, weakest first.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
pub const COMPACTION_BETA: &str = "compact-2026-01-12";
pub const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Output room added to a small request on a model whose thinking cannot be
/// switched off, because thinking tokens count toward `max_tokens`.
const THINKING_HEADROOM: u32 = 4096;

/// How the model takes a thinking request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thinking {
    /// `{"type": "adaptive"}`; the model decides how much to think.
    Adaptive,
    /// Only a fixed `budget_tokens`. Kairos does not build that request, so
    /// such a model is not served.
    BudgetOnly,
}

/// How a request on this model can run with little or no thinking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingOff {
    /// `{"type": "disabled"}` is accepted (at effort `high` or below).
    Disabled,
    /// `{"type": "disabled"}` is a 400; `{"type": "between_tools"}` turns it off.
    BetweenTools,
    /// Thinking cannot be turned off; only a low effort keeps it short.
    Never,
}

/// Who may use the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Open,
    /// Organizations verified through an Anthropic program only.
    Verified,
}

/// Where a row came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The table in this file.
    Builtin,
    /// The Models API only; capabilities Kairos cannot learn from it stay off.
    Api,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub access: Access,
    pub thinking: Thinking,
    pub thinking_off: ThinkingOff,
    /// Effort levels the model accepts, weakest first. Empty: the parameter is rejected.
    pub efforts: Vec<&'static str>,
    /// Largest `max_tokens`, when known.
    pub max_output: Option<u32>,
    /// The context window: the most input tokens one request may carry, when known.
    pub max_input: Option<u32>,
    /// A request whose input (cache reads and writes included) is longer than this many tokens
    /// is billed at a higher rate, when the model has such a step.
    pub price_step: Option<u32>,
    /// Server-side compaction (`compact_20260112`).
    pub compaction: bool,
    /// Server-side retry on another model after a refusal.
    pub fallbacks: bool,
    /// The tool search tool and `defer_loading`.
    pub tool_search: bool,
    /// `cache_control` with `ttl: "1h"`.
    pub cache_1h: bool,
    /// Thinking blocks are bound to the conversation prefix.
    pub preserved_thinking: bool,
    /// `{"role": "system"}` messages inside the conversation.
    pub system_messages: bool,
    /// `computer_toolset_20260801`, which Kairos's screen control needs.
    pub computer_toolset: bool,
    /// The dynamic-filtering web search and fetch versions.
    pub dynamic_web: bool,
    /// `document` blocks (PDF) inside a tool result; without, the text is extracted instead.
    pub document_tool_results: bool,
}

const ALL_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const NO_XHIGH: &[&str] = &["low", "medium", "high", "max"];

impl Model {
    /// What is assumed of a model nobody has described: the plainest request.
    fn plain(id: &str, name: &str, source: Source) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            source,
            access: Access::Open,
            thinking: Thinking::Adaptive,
            thinking_off: ThinkingOff::Disabled,
            efforts: vec!["low", "medium", "high"],
            max_output: None,
            max_input: None,
            price_step: None,
            compaction: false,
            fallbacks: false,
            tool_search: false,
            cache_1h: false,
            preserved_thinking: false,
            system_messages: false,
            computer_toolset: false,
            dynamic_web: false,
            document_tool_results: false,
        }
    }

    /// A current model: every common feature on; rows switch off what they lack.
    fn current(id: &str, name: &str) -> Self {
        Self {
            efforts: ALL_EFFORTS.to_vec(),
            max_output: Some(128_000),
            max_input: Some(1_000_000),
            compaction: true,
            tool_search: true,
            cache_1h: true,
            document_tool_results: true,
            ..Self::plain(id, name, Source::Builtin)
        }
    }

    /// Turns a feature off, so its fallback is used. `Request` changes nothing here: a model that
    /// cannot answer a plain request is taken off the list instead.
    pub fn switch_off(&mut self, capability: Capability) {
        match capability {
            Capability::SystemMessages => self.system_messages = false,
            Capability::DocumentToolResults => self.document_tool_results = false,
            Capability::Fallbacks => self.fallbacks = false,
            Capability::Compaction => self.compaction = false,
            Capability::ToolSearch => self.tool_search = false,
            Capability::DynamicWeb => self.dynamic_web = false,
            Capability::ComputerToolset => self.computer_toolset = false,
            Capability::Cache1h => self.cache_1h = false,
            Capability::Request => {}
        }
    }

    /// Kairos can build a valid request for this model.
    pub fn serves(&self) -> bool {
        self.thinking == Thinking::Adaptive
    }

    /// The strongest level the model accepts that is not above `wanted`, or the
    /// weakest it accepts when all are above. `None` when the model takes no effort.
    pub fn effort_for(&self, wanted: &str) -> Option<&'static str> {
        let rank = |level: &str| EFFORT_LEVELS.iter().position(|known| *known == level);
        let wanted = rank(wanted)?;
        let below = self
            .efforts
            .iter()
            .copied()
            .filter(|level| rank(level) <= Some(wanted))
            .max_by_key(|l| rank(l));
        below.or_else(|| self.efforts.iter().copied().min_by_key(|level| rank(level)))
    }

    /// Sets the request's model-dependent parameters: thinking, effort, the
    /// output limit, fallbacks and compaction, with the betas they need. On a
    /// model without mid-conversation system messages, stored ones are sent as
    /// text in the user turn before them.
    pub fn shape(&self, request: &mut MessageRequest, shape: &Shape<'_>) {
        if let Some(max) = self.max_output {
            request.max_tokens = request.max_tokens.min(max);
        }
        if !self.system_messages {
            lower_system_messages(&mut request.messages);
        }
        if self.thinking == Thinking::Adaptive {
            let mut thinking = json!({"type": "adaptive", "display": "summarized"});
            // Earlier turns may have changed (a resumed task's tools, replaced
            // images); let the API drop thinking blocks that no longer match
            // instead of rejecting the request.
            if shape.relax_binding && self.preserved_thinking {
                thinking["block_binding"] = json!({"prefix_mismatch_behavior": "drop_block"});
                push_beta(request, BINDING_BETA);
            }
            request.thinking = Some(thinking);
        }
        if let Some(level) = self.effort_for(shape.effort) {
            request.output_config = Some(json!({"effort": level}));
        }
        if shape.refusal_fallback && self.fallbacks {
            request.fallbacks = Some(json!("default"));
            push_beta(request, FALLBACK_BETA);
        }
        if shape.compact_at_tokens > 0 && self.compaction {
            request.context_management = Some(json!({"edits": [{
                "type": "compact_20260112",
                "trigger": {"type": "input_tokens", "value": shape.compact_at_tokens},
            }]}));
            push_beta(request, COMPACTION_BETA);
        }
    }

    /// Makes a request that needs only a short text reply (a title, a check)
    /// as cheap and as certain to produce text as this model allows: thinking
    /// off where the model accepts that, the lowest effort, and room in
    /// `max_tokens` for thinking that cannot be turned off.
    pub fn shape_small(&self, request: &mut MessageRequest, text_tokens: u32) {
        request.max_tokens = text_tokens;
        match self.thinking_off {
            ThinkingOff::Disabled => request.thinking = Some(json!({"type": "disabled"})),
            ThinkingOff::BetweenTools => request.thinking = Some(json!({"type": "between_tools"})),
            ThinkingOff::Never => request.max_tokens += THINKING_HEADROOM,
        }
        if let Some(level) = self.effort_for("low") {
            request.output_config = Some(json!({"effort": level}));
        }
        if let Some(max) = self.max_output {
            request.max_tokens = request.max_tokens.min(max);
        }
    }

    /// The `cache_control` value for a breakpoint that should live an hour,
    /// or the default five minutes where the model has no hour.
    pub fn cache_control(&self, long: bool) -> Value {
        if long && self.cache_1h {
            json!({"type": "ephemeral", "ttl": "1h"})
        } else {
            json!({"type": "ephemeral"})
        }
    }
}

/// Moves every `role: "system"` message into the user message before it, as text blocks. Only
/// the request changes: a stored conversation keeps its notes as they were written, so it can
/// continue on a model that takes them and on one that does not, and the lowered history is the
/// same bytes on every request.
fn lower_system_messages(messages: &mut Vec<Message>) {
    if !messages.iter().any(|message| message.role == Role::System) {
        return;
    }
    let mut lowered: Vec<Message> = Vec::with_capacity(messages.len());
    for message in messages.drain(..) {
        if message.role != Role::System {
            lowered.push(message);
            continue;
        }
        match lowered.last_mut() {
            Some(last) if last.role == Role::User => last.content.extend(message.content),
            // The API joins consecutive user turns, so a note with no user turn before it
            // becomes one of its own.
            _ => lowered.push(Message::user(message.content)),
        }
    }
    *messages = lowered;
}

fn push_beta(request: &mut MessageRequest, beta: &str) {
    if !request.betas.iter().any(|known| known == beta) {
        request.betas.push(beta.to_owned());
    }
}

/// What a request asks for, before the model decides what it can have.
#[derive(Debug, Clone, Copy)]
pub struct Shape<'a> {
    /// `low` ... `max`.
    pub effort: &'a str,
    /// Input tokens that trigger compaction; 0 is off.
    pub compact_at_tokens: u32,
    pub refusal_fallback: bool,
    /// Ask the API to drop thinking blocks that no longer match their prefix.
    pub relax_binding: bool,
}

fn builtin_rows() -> Vec<Model> {
    let fable = |id: &str, name: &str| Model {
        thinking_off: ThinkingOff::Never,
        system_messages: true,
        dynamic_web: true,
        ..Model::current(id, name)
    };
    let mythos = |id: &str, name: &str| Model { access: Access::Verified, ..fable(id, name) };
    let mut fable_5_2 = fable("claude-fable-5-2", "Claude Fable 5.2");
    let mut fable_5_1 = fable("claude-fable-5-1", "Claude Fable 5.1");
    let mut mythos_5_2 = mythos("claude-mythos-5-2", "Claude Mythos 5.2");
    let mut mythos_5_1 = mythos("claude-mythos-5-1", "Claude Mythos 5.1");
    fable_5_2.fallbacks = true;
    fable_5_1.fallbacks = true;
    for model in [&mut fable_5_2, &mut mythos_5_2, &mut fable_5_1, &mut mythos_5_1] {
        model.preserved_thinking = true;
    }
    fable_5_2.computer_toolset = true;
    mythos_5_2.computer_toolset = true;

    let opus_5_5 = Model {
        thinking_off: ThinkingOff::Never,
        fallbacks: true,
        preserved_thinking: true,
        system_messages: true,
        computer_toolset: true,
        dynamic_web: true,
        ..Model::current("claude-opus-5-5", "Claude Opus 5.5")
    };
    let opus_5 = Model {
        fallbacks: true,
        system_messages: true,
        dynamic_web: true,
        ..Model::current("claude-opus-5", "Claude Opus 5")
    };
    let opus_4_8 = Model {
        system_messages: true,
        dynamic_web: true,
        ..Model::current("claude-opus-4-8", "Claude Opus 4.8")
    };
    let opus_4_7 =
        Model { dynamic_web: true, ..Model::current("claude-opus-4-7", "Claude Opus 4.7") };
    let opus_4_6 = Model {
        efforts: NO_XHIGH.to_vec(),
        dynamic_web: true,
        ..Model::current("claude-opus-4-6", "Claude Opus 4.6")
    };
    let sonnet_5_5 = Model {
        thinking_off: ThinkingOff::BetweenTools,
        fallbacks: true,
        preserved_thinking: true,
        system_messages: true,
        computer_toolset: true,
        dynamic_web: true,
        ..Model::current("claude-sonnet-5-5", "Claude Sonnet 5.5")
    };
    let sonnet_5 =
        Model { dynamic_web: true, ..Model::current("claude-sonnet-5", "Claude Sonnet 5") };
    let sonnet_4_6 = Model {
        efforts: NO_XHIGH.to_vec(),
        dynamic_web: true,
        ..Model::current("claude-sonnet-4-6", "Claude Sonnet 4.6")
    };
    let haiku_5_5 = Model {
        price_step: Some(100_000),
        preserved_thinking: true,
        system_messages: true,
        computer_toolset: true,
        ..Model::current("claude-haiku-5-5", "Claude Haiku 5.5")
    };
    // Manual thinking budgets only, no effort: the request Kairos builds is a 400 here.
    let haiku_4_5 = Model {
        thinking: Thinking::BudgetOnly,
        efforts: Vec::new(),
        max_output: Some(64_000),
        max_input: Some(200_000),
        compaction: false,
        ..Model::current("claude-haiku-4-5", "Claude Haiku 4.5")
    };
    let fable_5 = fable("claude-fable-5", "Claude Fable 5");
    let mythos_5 = mythos("claude-mythos-5", "Claude Mythos 5");

    vec![
        fable_5_2, mythos_5_2, opus_5_5, sonnet_5_5, haiku_5_5, fable_5_1, mythos_5_1, fable_5,
        mythos_5, opus_5, sonnet_5, opus_4_8, opus_4_7, opus_4_6, sonnet_4_6, haiku_4_5,
    ]
}

/// A feature of a model that a live probe can switch off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// A plain request as the agent builds it; failing it removes the model from the list.
    Request,
    SystemMessages,
    DocumentToolResults,
    Fallbacks,
    Compaction,
    ToolSearch,
    /// The dynamic-filtering web tool versions; without, the basic ones are sent.
    DynamicWeb,
    ComputerToolset,
    /// The one-hour cache lifetime; without, the five-minute one.
    Cache1h,
}

/// What a live probe found: `ok` false means the model refused the feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// A model id, or `*` for every model.
    pub model: String,
    pub capability: Capability,
    pub ok: bool,
}

/// A model as the Models API describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiModel {
    pub id: String,
    pub display_name: String,
    pub max_output: Option<u32>,
    /// The context window (`max_input_tokens`).
    pub max_input: Option<u32>,
    capabilities: Value,
}

impl ApiModel {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_owned();
        Some(Self {
            display_name: value
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned(),
            max_output: value
                .get("max_tokens")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            max_input: value
                .get("max_input_tokens")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            capabilities: value.get("capabilities").cloned().unwrap_or(Value::Null),
            id,
        })
    }

    fn flag(&self, path: &[&str]) -> Option<bool> {
        let mut at = &self.capabilities;
        for key in path {
            at = at.get(*key)?;
        }
        at.get("supported")?.as_bool()
    }

    /// Effort levels the API lists as supported, or `None` when it says nothing about effort.
    fn efforts(&self) -> Option<Vec<&'static str>> {
        if self.flag(&["effort"]) == Some(false) {
            return Some(Vec::new());
        }
        let listed: Vec<_> = EFFORT_LEVELS
            .iter()
            .copied()
            .filter_map(|level| self.flag(&["effort", level]).map(|ok| (level, ok)))
            .collect();
        (!listed.is_empty())
            .then(|| listed.into_iter().filter(|(_, ok)| *ok).map(|(level, _)| level).collect())
    }
}

/// Every model Kairos knows, with what the Models API added.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    models: BTreeMap<String, Model>,
    /// Ids in the order the UI lists them.
    order: Vec<String>,
    /// Ids the Models API listed; `None` when it was not asked or failed.
    listed: Option<Vec<String>>,
    /// Ids a live probe found unusable: they are not offered.
    hidden: Vec<String>,
    /// The catalog as it was before probe findings were applied, so probes can run again on
    /// what the table and the API say.
    unprobed: Option<Box<Catalog>>,
}

impl Catalog {
    /// The table alone.
    pub fn builtin() -> Self {
        let rows = builtin_rows();
        Self {
            order: rows.iter().map(|m| m.id.clone()).collect(),
            models: rows.into_iter().map(|m| (m.id.clone(), m)).collect(),
            listed: None,
            hidden: Vec::new(),
            unprobed: None,
        }
    }

    /// The table, overlaid with what the Models API reported.
    pub fn with_api(&self, api: &[ApiModel]) -> Self {
        let mut catalog = self.clone();
        for reported in api {
            let known = catalog.models.contains_key(&reported.id);
            // A dated id the table knows by its undated row starts from that row, so it keeps
            // what the Models API cannot report (fallbacks, tool search, system messages, ...).
            let mut model = catalog
                .models
                .remove(&reported.id)
                .or_else(|| {
                    catalog.get(&reported.id).cloned().map(|row| Model {
                        id: reported.id.clone(),
                        name: reported.display_name.clone(),
                        ..row
                    })
                })
                .unwrap_or_else(|| Model::plain(&reported.id, &reported.display_name, Source::Api));
            match (
                reported.flag(&["thinking", "types", "adaptive"]),
                reported.flag(&["thinking", "types", "enabled"]),
            ) {
                (Some(true), _) => model.thinking = Thinking::Adaptive,
                (Some(false), Some(true)) => model.thinking = Thinking::BudgetOnly,
                _ => {}
            }
            if let Some(efforts) = reported.efforts() {
                model.efforts = efforts;
            }
            if let Some(compaction) = reported.flag(&["context_management", "compact_20260112"]) {
                model.compaction = compaction;
            }
            if reported.max_output.is_some() {
                model.max_output = reported.max_output;
            }
            if reported.max_input.is_some() {
                model.max_input = reported.max_input;
            }
            // A dated id whose undated alias is listed too is not offered twice.
            let alias_listed =
                undated(&reported.id).is_some_and(|base| api.iter().any(|other| other.id == base));
            if !known && !alias_listed {
                catalog.order.push(reported.id.clone());
            }
            catalog.models.insert(reported.id.clone(), model);
        }
        catalog.listed = Some(api.iter().map(|m| m.id.clone()).collect());
        catalog
    }

    /// The row for `id`; a dated id (`...-20251001`) finds its undated row. A model
    /// nobody described gets the plainest request.
    pub fn find(&self, id: &str) -> Model {
        self.get(id).cloned().unwrap_or_else(|| Model::plain(id, id, Source::Api))
    }

    pub fn get(&self, id: &str) -> Option<&Model> {
        self.models.get(id).or_else(|| self.models.get(undated(id)?))
    }

    /// Ids the UI offers, newest first: models Kairos can serve, and for those
    /// restricted to verified organizations only when the Models API lists them.
    pub fn offered(&self) -> Vec<String> {
        self.order
            .iter()
            .filter_map(|id| self.models.get(id))
            .filter(|model| model.serves())
            .filter(|model| !self.hidden.contains(&model.id))
            .filter(|model| match (&self.listed, model.access) {
                (Some(listed), _) => listed.contains(&model.id),
                (None, Access::Open) => true,
                (None, Access::Verified) => false,
            })
            .map(|model| model.id.clone())
            .collect()
    }

    /// The catalog with what live probes found out: a feature a model failed on is switched
    /// off for it (`model` `*` means every model), and a model that cannot answer a plain
    /// request is no longer offered.
    pub fn with_findings(&self, findings: &[Finding]) -> Self {
        let mut catalog = self.clone();
        catalog.unprobed =
            Some(Box::new(self.unprobed.as_deref().cloned().unwrap_or_else(|| self.clone())));
        for finding in findings.iter().filter(|finding| !finding.ok) {
            let ids: Vec<String> = if finding.model == "*" {
                catalog.models.keys().cloned().collect()
            } else {
                vec![finding.model.clone()]
            };
            for id in ids {
                if finding.capability == Capability::Request {
                    if !catalog.hidden.contains(&id) {
                        catalog.hidden.push(id);
                    }
                    continue;
                }
                if let Some(model) = catalog.models.get_mut(&id) {
                    model.switch_off(finding.capability);
                }
            }
        }
        catalog
    }

    /// The catalog without any probe findings.
    pub fn unprobed(&self) -> Self {
        self.unprobed.as_deref().cloned().unwrap_or_else(|| self.clone())
    }

    /// Whether the Models API contributed.
    pub fn from_api(&self) -> bool {
        self.listed.is_some()
    }
}

/// `claude-x-1-20251001` without its date, or `None` when the id carries none.
fn undated(id: &str) -> Option<&str> {
    let (base, date) = id.rsplit_once('-')?;
    (date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit())).then_some(base)
}

static CURRENT: LazyLock<RwLock<Arc<Catalog>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Catalog::builtin())));

/// The catalog in use: the table until [`install`] is called.
pub fn current() -> Arc<Catalog> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Makes `catalog` the one [`current`] returns.
pub fn install(catalog: Catalog) {
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(catalog);
}

/// Shorthand for `current().find(id)`.
pub fn find(id: &str) -> Model {
    current().find(id)
}

/// How a catalog came to be, for `kairos doctor` and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Asked the Models API just now.
    Live,
    /// A cache younger than the allowed age.
    Cache,
    /// The API failed; an older cache was used.
    StaleCache(String),
    /// The API failed and there is no cache: the table alone.
    Table(String),
}

impl Origin {
    pub fn describe(&self) -> String {
        match self {
            Self::Live => "Models API (live)".to_owned(),
            Self::Cache => "Models API (cached)".to_owned(),
            Self::StaleCache(error) => format!("old cache of the Models API ({error})"),
            Self::Table(error) => format!("built-in table only ({error})"),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    fetched_at: u64,
    data: Vec<Value>,
}

impl Client {
    /// Lists the models the account can use (`GET /v1/models`), all pages.
    pub async fn list_models(&self) -> Result<Vec<Value>, LlmError> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..10 {
            let mut path = "/v1/models?limit=1000".to_owned();
            if let Some(id) = &after {
                path.push_str(&format!("&after_id={id}"));
            }
            let page = self.get_json(&path).await?;
            let data = page.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
            all.extend(data);
            let more = page.get("has_more").and_then(Value::as_bool).unwrap_or(false);
            after = page.get("last_id").and_then(Value::as_str).map(str::to_owned);
            if !more || after.is_none() {
                break;
            }
        }
        Ok(all)
    }
}

/// The catalog from the Models API with a disk cache: a cache younger than
/// `max_age` is used as it is, otherwise the API is asked and the answer
/// saved. If that fails the older cache, or the table alone, stands in.
pub async fn refresh_cached(
    client: &Client,
    cache: &Path,
    max_age: Duration,
    now: SystemTime,
) -> (Catalog, Origin) {
    let now_secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let stored: Option<CacheFile> =
        std::fs::read_to_string(cache).ok().and_then(|text| serde_json::from_str(&text).ok());
    let overlay = |data: &[Value]| {
        let api: Vec<ApiModel> = data.iter().filter_map(ApiModel::from_json).collect();
        Catalog::builtin().with_api(&api)
    };
    if let Some(file) =
        stored.as_ref().filter(|f| now_secs.saturating_sub(f.fetched_at) < max_age.as_secs())
    {
        return (overlay(&file.data), Origin::Cache);
    }
    match client.list_models().await {
        Ok(data) if !data.is_empty() => {
            let file = CacheFile { fetched_at: now_secs, data };
            if let Ok(bytes) = serde_json::to_vec(&file) {
                let written = cache
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| std::fs::write(cache, bytes));
                if let Err(error) = written {
                    tracing::warn!(%error, "cannot save the models cache");
                }
            }
            (overlay(&file.data), Origin::Live)
        }
        Ok(_) => fallback(stored, "the Models API listed no models".to_owned(), overlay),
        Err(error) => fallback(stored, error.to_string(), overlay),
    }
}

fn fallback(
    stored: Option<CacheFile>,
    error: String,
    overlay: impl Fn(&[Value]) -> Catalog,
) -> (Catalog, Origin) {
    match stored {
        Some(file) => (overlay(&file.data), Origin::StaleCache(error)),
        None => (Catalog::builtin(), Origin::Table(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> MessageRequest {
        MessageRequest::new("m", 64_000, vec![Message::user_text("hi")])
    }

    fn shaped(model: &Model, effort: &str, relax: bool) -> MessageRequest {
        let mut request = request();
        model.shape(
            &mut request,
            &Shape {
                effort,
                compact_at_tokens: 150_000,
                refusal_fallback: true,
                relax_binding: relax,
            },
        );
        request
    }

    #[test]
    fn a_failed_probe_switches_the_feature_off_for_that_model_only() {
        let catalog = Catalog::builtin().with_findings(&[
            Finding {
                model: "claude-opus-5-5".into(),
                capability: Capability::SystemMessages,
                ok: false,
            },
            Finding {
                model: "claude-opus-5-5".into(),
                capability: Capability::DocumentToolResults,
                ok: true,
            },
            Finding {
                model: "claude-sonnet-5-5".into(),
                capability: Capability::Request,
                ok: false,
            },
            Finding { model: "*".into(), capability: Capability::Compaction, ok: false },
        ]);
        assert!(!catalog.find("claude-opus-5-5").system_messages);
        assert!(catalog.find("claude-sonnet-5-5").system_messages);
        assert!(catalog.find("claude-opus-5-5").document_tool_results);
        assert!(
            !catalog.find("claude-opus-5-5").compaction
                && !catalog.find("claude-haiku-5-5").compaction
        );
        let offered = catalog.offered();
        assert!(!offered.contains(&"claude-sonnet-5-5".to_owned()), "{offered:?}");
        assert!(offered.contains(&"claude-opus-5-5".to_owned()));
        // A request on the model with compaction switched off carries none.
        let request = shaped(&catalog.find("claude-opus-5-5"), "high", false);
        assert!(request.context_management.is_none());

        // The tool columns are switched off the same way.
        let catalog = Catalog::builtin().with_findings(
            &[
                Capability::ToolSearch,
                Capability::DynamicWeb,
                Capability::ComputerToolset,
                Capability::Cache1h,
            ]
            .map(|capability| Finding {
                model: "claude-opus-5-5".into(),
                capability,
                ok: false,
            }),
        );
        let opus = catalog.find("claude-opus-5-5");
        assert!(!opus.tool_search && !opus.dynamic_web && !opus.computer_toolset && !opus.cache_1h);
        assert!(opus.cache_control(true).get("ttl").is_none());
        assert!(catalog.find("claude-sonnet-5-5").dynamic_web);
    }

    #[test]
    fn every_row_builds_a_request_it_accepts() {
        let catalog = Catalog::builtin();
        for id in &catalog.order {
            let model = catalog.find(id);
            for wanted in EFFORT_LEVELS {
                for relax in [false, true] {
                    let request = shaped(&model, wanted, relax);
                    let body = serde_json::to_value(&request).expect("json");
                    // Never the manual budget, never sampling parameters.
                    assert!(body.to_string().find("budget_tokens").is_none(), "{id}");
                    assert!(body.get("temperature").is_none() && body.get("top_p").is_none());
                    // Effort only where the model has it, and only a level it lists.
                    match body.get("output_config") {
                        Some(config) => {
                            let level = config["effort"].as_str().expect("effort");
                            assert!(model.efforts.contains(&level), "{id} got effort {level}");
                        }
                        None => assert!(model.efforts.is_empty(), "{id}"),
                    }
                    assert_eq!(body.get("fallbacks").is_some(), model.fallbacks, "{id}");
                    assert_eq!(body.get("context_management").is_some(), model.compaction, "{id}");
                    let betas = request.betas.join(",");
                    assert_eq!(betas.contains(FALLBACK_BETA), model.fallbacks, "{id}");
                    assert_eq!(betas.contains(COMPACTION_BETA), model.compaction, "{id}");
                    assert_eq!(
                        betas.contains(BINDING_BETA),
                        relax && model.preserved_thinking && model.serves(),
                        "{id}"
                    );
                    assert_eq!(body.get("thinking").is_some(), model.serves(), "{id}");
                    if let Some(thinking) = body.get("thinking") {
                        assert_eq!(thinking["type"], "adaptive", "{id}");
                    }
                    assert!(request.max_tokens <= model.max_output.unwrap_or(u32::MAX));
                }
            }
        }
    }

    #[test]
    fn rows_state_what_the_models_accept() {
        let catalog = Catalog::builtin();
        let row = |id: &str| catalog.find(id);
        // 4.6 models have no xhigh: it falls back to high, and max is kept.
        assert_eq!(row("claude-opus-4-6").effort_for("xhigh"), Some("high"));
        assert_eq!(row("claude-sonnet-4-6").effort_for("max"), Some("max"));
        assert_eq!(row("claude-opus-5-5").effort_for("xhigh"), Some("xhigh"));
        // Haiku 4.5 takes no effort and only manual thinking budgets: not served.
        assert!(!row("claude-haiku-4-5").serves());
        assert_eq!(row("claude-haiku-4-5").effort_for("high"), None);
        assert!(!catalog.offered().contains(&"claude-haiku-4-5".to_owned()));
        // Fallbacks exactly where the API documents them.
        let with_fallbacks: Vec<_> =
            catalog.order.iter().filter(|id| catalog.find(id).fallbacks).cloned().collect();
        assert_eq!(
            with_fallbacks,
            [
                "claude-fable-5-2",
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "claude-fable-5-1",
                "claude-opus-5"
            ]
        );
        assert!(!row("claude-haiku-5-5").fallbacks);
        // Mid-conversation system messages: not on Sonnet 5 or the 4.6/4.7 models.
        for id in ["claude-sonnet-5", "claude-opus-4-7", "claude-opus-4-6", "claude-sonnet-4-6"] {
            assert!(!row(id).system_messages, "{id}");
        }
        for id in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"] {
            assert!(row(id).system_messages, "{id}");
        }
        // Compaction is not offered on Haiku 4.5.
        assert!(!row("claude-haiku-4-5").compaction && row("claude-haiku-5-5").compaction);
    }

    #[test]
    fn a_request_on_the_default_model_has_the_expected_shape() {
        let model = Catalog::builtin().find("claude-opus-5-5");
        let request = shaped(&model, "high", true);
        let body = serde_json::to_value(&request).expect("json");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["thinking"]["display"], "summarized");
        assert_eq!(body["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["context_management"]["edits"][0]["trigger"]["value"], 150_000);
        assert_eq!(
            request.betas,
            [BINDING_BETA, FALLBACK_BETA, COMPACTION_BETA].map(str::to_owned)
        );
    }

    #[test]
    fn dated_ids_find_their_row_and_unknown_models_get_the_plainest_request() {
        let catalog = Catalog::builtin();
        assert_eq!(catalog.find("claude-haiku-4-5-20251001").id, "claude-haiku-4-5");
        let unknown = catalog.find("claude-future-9");
        assert_eq!(unknown.source, Source::Api);
        let body = serde_json::to_value(shaped(&unknown, "max", true)).expect("json");
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("fallbacks").is_none() && body.get("context_management").is_none());
        assert!(body["thinking"].get("block_binding").is_none());
    }

    #[test]
    fn small_requests_keep_room_for_text() {
        let catalog = Catalog::builtin();
        let mut request = request();
        catalog.find("claude-haiku-5-5").shape_small(&mut request, 64);
        assert_eq!(request.thinking, Some(json!({"type": "disabled"})));
        assert_eq!(
            (request.max_tokens, request.output_config),
            (64, Some(json!({"effort": "low"})))
        );

        let mut request = self::request();
        catalog.find("claude-sonnet-5-5").shape_small(&mut request, 64);
        assert_eq!(request.thinking, Some(json!({"type": "between_tools"})));

        // Thinking cannot be switched off: low effort, and tokens beyond the text.
        let mut request = self::request();
        catalog.find("claude-opus-5-5").shape_small(&mut request, 64);
        assert!(request.thinking.is_none() && request.max_tokens > 64);
    }

    #[test]
    fn one_hour_cache_only_where_supported() {
        let catalog = Catalog::builtin();
        assert_eq!(catalog.find("claude-opus-5-5").cache_control(true)["ttl"], "1h");
        assert!(catalog.find("claude-opus-5-5").cache_control(false).get("ttl").is_none());
        assert!(catalog.find("claude-future-9").cache_control(true).get("ttl").is_none());
    }

    fn api_model(id: &str, adaptive: bool, efforts: &[&str], compaction: bool) -> Value {
        let mut effort = serde_json::Map::new();
        effort.insert("supported".into(), json!(!efforts.is_empty()));
        for level in EFFORT_LEVELS {
            effort.insert(level.into(), json!({"supported": efforts.contains(&level)}));
        }
        json!({
            "id": id, "display_name": id, "max_input_tokens": 1_000_000, "max_tokens": 32_000,
            "capabilities": {
                "thinking": {"supported": true, "types": {
                    "adaptive": {"supported": adaptive}, "enabled": {"supported": !adaptive}}},
                "effort": effort,
                "context_management": {"compact_20260112": {"supported": compaction}},
            },
        })
    }

    #[test]
    fn the_models_api_overlays_the_table_and_adds_models() {
        let api: Vec<ApiModel> = [
            api_model("claude-opus-5-5", true, &["low", "high"], false),
            api_model("claude-new-1", true, &["low", "medium", "high", "xhigh"], true),
            api_model("claude-haiku-4-5", false, &[], false),
        ]
        .iter()
        .filter_map(ApiModel::from_json)
        .collect();
        let catalog = Catalog::builtin().with_api(&api);

        let opus = catalog.find("claude-opus-5-5");
        assert_eq!(opus.efforts, ["low", "high"]);
        assert_eq!(opus.effort_for("max"), Some("high"));
        assert!(!opus.compaction);
        assert_eq!(opus.max_output, Some(32_000));
        // What the API cannot tell stays as in the table.
        assert!(opus.fallbacks && opus.system_messages);

        let new = catalog.find("claude-new-1");
        assert_eq!(new.source, Source::Api);
        assert!(new.compaction && !new.fallbacks && !new.system_messages);
        assert_eq!(new.max_input, Some(1_000_000));
        assert_eq!(new.effort_for("max"), Some("xhigh"));

        // Only models the API lists are offered; unserved ones never are.
        assert_eq!(catalog.offered(), ["claude-opus-5-5", "claude-new-1"]);
        assert!(catalog.from_api() && !Catalog::builtin().from_api());
        assert!(!Catalog::builtin().offered().iter().any(|id| id.contains("mythos")));
    }

    #[test]
    fn every_row_knows_its_context_window_and_the_api_can_correct_it() {
        let catalog = Catalog::builtin();
        for id in catalog.offered() {
            assert_eq!(catalog.find(&id).max_input, Some(1_000_000), "{id}");
        }
        assert_eq!(catalog.find("claude-haiku-4-5").max_input, Some(200_000));
        assert_eq!(catalog.find("claude-future-9").max_input, None, "nobody described it");
        // Only Haiku 5.5 bills a long prompt at a higher rate.
        let stepped: Vec<String> = catalog
            .offered()
            .into_iter()
            .filter(|id| catalog.find(id).price_step.is_some())
            .collect();
        assert_eq!(stepped, ["claude-haiku-5-5"]);
        assert_eq!(catalog.find("claude-haiku-5-5").price_step, Some(100_000));
        let api =
            [ApiModel::from_json(&json!({"id": "claude-small-1", "max_input_tokens": 100_000}))
                .expect("model")];
        assert_eq!(catalog.with_api(&api).find("claude-small-1").max_input, Some(100_000));
    }

    fn client(server: &crate::testing::MockServer) -> Client {
        let options = crate::ClientOptions {
            base_url: server.base_url.clone(),
            max_retries: 0,
            initial_backoff: Duration::ZERO,
        };
        Client::new("test-key", options).expect("client")
    }

    #[tokio::test]
    async fn the_catalog_is_fetched_cached_and_falls_back_to_the_table() {
        let server = crate::testing::MockServer::start(Vec::new()).await;
        let dir = std::env::temp_dir().join(format!("kairos-models-{}", std::process::id()));
        let cache = dir.join("models.json");
        let _ = std::fs::remove_dir_all(&dir);
        let start = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let day = Duration::from_secs(86_400);

        // No answer and no cache: the table, and the reason.
        let (catalog, origin) = refresh_cached(&client(&server), &cache, day, start).await;
        assert!(matches!(origin, Origin::Table(_)), "{origin:?}");
        assert!(!catalog.from_api());

        server.set_models(json!({"data": [api_model("claude-opus-5-5", true, &["low"], true)], "has_more": false}));
        let (catalog, origin) = refresh_cached(&client(&server), &cache, day, start).await;
        assert_eq!(origin, Origin::Live);
        assert_eq!(catalog.find("claude-opus-5-5").efforts, ["low"]);
        let request = &server.model_requests()[1];
        assert_eq!(request.header("x-api-key"), Some("test-key"));
        assert_eq!(request.header("anthropic-version"), Some(crate::API_VERSION));

        // Within the age the cache answers without a request.
        let asked = server.model_requests().len();
        let (_, origin) = refresh_cached(&client(&server), &cache, day, start + day / 2).await;
        assert_eq!((origin, server.model_requests().len()), (Origin::Cache, asked));

        // Past the age the API is asked again; if it fails the old cache stands in.
        let broken = crate::testing::MockServer::start(Vec::new()).await;
        let (catalog, origin) =
            refresh_cached(&client(&broken), &cache, day, start + day * 2).await;
        assert!(matches!(origin, Origin::StaleCache(_)), "{origin:?}");
        assert_eq!(catalog.find("claude-opus-5-5").efforts, ["low"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stored_system_notes_become_text_on_a_model_without_them() {
        let catalog = Catalog::builtin();
        let history = || {
            vec![
                Message::user_text("hi"),
                Message::system_text("[Kairos clock] Monday"),
                Message::assistant(vec![crate::Block::text("hello")]),
                Message::user_text("and today?"),
                Message::system_text("[Kairos clock] Tuesday"),
            ]
        };
        let shape = Shape {
            effort: "high",
            compact_at_tokens: 0,
            refusal_fallback: false,
            relax_binding: false,
        };
        let mut request = MessageRequest::new("m", 1000, history());
        catalog.find("claude-sonnet-5").shape(&mut request, &shape);
        assert!(request.messages.iter().all(|m| m.role != Role::System));
        assert_eq!(request.messages.len(), 3);
        let texts = |message: &Message| -> Vec<String> {
            message.content.iter().filter_map(crate::Block::as_text).map(str::to_owned).collect()
        };
        assert_eq!(texts(&request.messages[0]), ["hi", "[Kairos clock] Monday"]);
        assert_eq!(texts(&request.messages[2]), ["and today?", "[Kairos clock] Tuesday"]);
        // Lowering is deterministic, so the prefix is the same bytes on every request.
        let mut again = MessageRequest::new("m", 1000, history());
        catalog.find("claude-sonnet-5").shape(&mut again, &shape);
        assert_eq!(
            serde_json::to_value(&request.messages).expect("json"),
            serde_json::to_value(&again.messages).expect("json")
        );
        // A model that takes them gets them as stored.
        let mut kept = MessageRequest::new("m", 1000, history());
        catalog.find("claude-opus-5-5").shape(&mut kept, &shape);
        assert_eq!(kept.messages, history());
        // After a probe switched the feature off, the same model lowers them too.
        let probed = catalog.with_findings(&[Finding {
            model: "claude-opus-5-5".into(),
            capability: Capability::SystemMessages,
            ok: false,
        }]);
        let mut lowered = MessageRequest::new("m", 1000, history());
        probed.find("claude-opus-5-5").shape(&mut lowered, &shape);
        assert!(lowered.messages.iter().all(|m| m.role != Role::System));
        // A note with no user turn before it becomes a user turn of its own.
        let mut odd =
            MessageRequest::new("m", 1000, vec![Message::system_text("[Kairos clock] x")]);
        catalog.find("claude-sonnet-5").shape(&mut odd, &shape);
        assert_eq!(odd.messages[0].role, Role::User);
    }

    #[test]
    fn a_dated_id_from_the_models_api_keeps_the_capabilities_of_its_row() {
        let api: Vec<ApiModel> = [
            api_model("claude-opus-5-5-20260501", true, &["low", "high"], true),
            api_model("claude-sonnet-5-5-20260601", true, &["low", "high"], true),
            api_model("claude-sonnet-5-5", true, &["low", "high"], true),
        ]
        .iter()
        .filter_map(ApiModel::from_json)
        .collect();
        let catalog = Catalog::builtin().with_api(&api);
        let dated = catalog.find("claude-opus-5-5-20260501");
        assert_eq!(dated.id, "claude-opus-5-5-20260501");
        assert_eq!(dated.source, Source::Builtin);
        assert!(dated.fallbacks && dated.system_messages && dated.tool_search && dated.cache_1h);
        assert!(dated.document_tool_results && dated.computer_toolset);
        assert_eq!(dated.efforts, ["low", "high"], "what the API reports still applies");
        // Listed alone, the dated id is offered; listed next to its alias, only the alias is.
        let offered = catalog.offered();
        assert!(offered.contains(&"claude-opus-5-5-20260501".to_owned()), "{offered:?}");
        assert!(!offered.contains(&"claude-sonnet-5-5-20260601".to_owned()), "{offered:?}");
        assert!(offered.contains(&"claude-sonnet-5-5".to_owned()));
        assert!(catalog.find("claude-sonnet-5-5-20260601").fallbacks);
    }

    #[test]
    fn an_answer_without_capabilities_changes_nothing() {
        let api = [ApiModel::from_json(&json!({"id": "claude-opus-5-5"})).expect("model")];
        let catalog = Catalog::builtin().with_api(&api);
        assert_eq!(catalog.find("claude-opus-5-5"), Catalog::builtin().find("claude-opus-5-5"));
    }
}
