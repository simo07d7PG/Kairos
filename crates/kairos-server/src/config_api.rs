//! Editing the settings from the UI: which settings can be changed, their
//! current and default values, and writing the config file.
//!
//! Changes go into the file with `toml_edit`, so comments, key order and keys
//! this version does not know stay as they were. Settings that can apply
//! without a restart do so for conversations that start afterwards; the rest
//! are saved and reported as waiting for a restart.

use std::{collections::BTreeMap, fs, path::Path};

use kairos_core::{Config, config::ConversationContext, config_edit};
use kairos_llm::models::{Catalog, Model};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::jobs::ConfigState;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Model,
    Choice(&'static [&'static str]),
    Int {
        min: i64,
        max: i64,
    },
    Float,
    Bool,
    Multi(&'static [&'static str]),
    List,
    /// A folder; empty means the built-in location.
    Path,
    /// A global shortcut such as `Ctrl+Alt+Space`; empty turns it off.
    Shortcut,
    /// Quiet hours as `22:00-08:00`; empty means none.
    Hours,
    /// Times of day as `09:00`, at most a few; an empty list turns the feature off.
    Times,
}

struct Field {
    key: &'static str,
    group: &'static str,
    kind: Kind,
    /// Needs a restart to take effect.
    restart: bool,
}

const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// `llm.conversation_context`, as the config file spells each choice.
const CONTEXTS: &[&str] = &["standard", "wide", "max"];
const CONTEXT_CHOICES: [ConversationContext; 3] =
    [ConversationContext::Standard, ConversationContext::Wide, ConversationContext::Max];
const SHELL: &[&str] = &["auto", "ask"];
const DESKTOP: &[&str] = &["ask_once", "ask", "auto"];
const MEMORY: &[&str] = &["guarded", "ask", "auto"];
const MCP: &[&str] = &["read_only", "ask", "auto"];
const WSL: &[&str] = &["auto", "off"];
const CLASSIFIER: &[&str] = &["extended", "basic"];
const VOICE_LANGUAGES: &[&str] = kairos_core::config::VOICE_LANGUAGES;
const CATEGORIES: &[&str] = &["delete", "send", "payment", "publish", "system_settings"];

const fn field(key: &'static str, group: &'static str, kind: Kind, restart: bool) -> Field {
    Field { key, group, kind, restart }
}

const FIELDS: &[Field] = &[
    field("llm.model", "model", Kind::Model, false),
    field("llm.effort", "model", Kind::Choice(EFFORTS), false),
    field("llm.max_tokens", "model", Kind::Int { min: 1, max: 128_000 }, false),
    field("llm.compact_at_tokens", "model", Kind::Int { min: 0, max: 10_000_000 }, false),
    field("llm.conversation_context", "model", Kind::Choice(CONTEXTS), false),
    field("llm.refusal_fallback", "model", Kind::Bool, false),
    field("budget.daily_usd", "budget", Kind::Float, false),
    field("budget.per_task_usd", "budget", Kind::Float, false),
    field("budget.won_per_usd", "budget", Kind::Float, false),
    field("tools.web", "tools", Kind::Bool, false),
    field("tools.desktop", "tools", Kind::Bool, false),
    field("tools.memory", "tools", Kind::Bool, false),
    field("tools.skills", "tools", Kind::Bool, false),
    field("tools.shell_timeout_secs", "tools", Kind::Int { min: 1, max: 3600 }, false),
    field("tools.mcp_timeout_secs", "tools", Kind::Int { min: 1, max: 3600 }, false),
    field("tools.mcp_search_after", "tools", Kind::Int { min: 0, max: 1000 }, false),
    field("tools.wsl", "tools", Kind::Choice(WSL), false),
    field("tools.max_images", "tools", Kind::Int { min: 2, max: 1000 }, false),
    field("policy.require_approval", "policy", Kind::Multi(CATEGORIES), false),
    field("policy.shell", "policy", Kind::Choice(SHELL), false),
    field("policy.desktop", "policy", Kind::Choice(DESKTOP), false),
    field("policy.memory", "policy", Kind::Choice(MEMORY), false),
    field("policy.sensitive_windows", "policy", Kind::List, false),
    field("policy.submit_windows", "policy", Kind::List, false),
    field("policy.classifier", "security", Kind::Choice(CLASSIFIER), false),
    field("policy.protect_state", "security", Kind::Bool, false),
    field("policy.tamper_check", "security", Kind::Bool, false),
    field("mcp.windows_registry", "advanced", Kind::Bool, false),
    field("mcp.windows_registry_approval", "advanced", Kind::Choice(MCP), false),
    field("server.bind", "advanced", Kind::Text, true),
    field("paths.default_workdir", "advanced", Kind::Path, true),
    field("paths.data_dir", "advanced", Kind::Path, true),
    field("app.close_to_tray", "app", Kind::Bool, false),
    field("app.autostart", "app", Kind::Bool, false),
    field("app.quick_shortcut", "app", Kind::Shortcut, false),
    field("app.update_check", "app", Kind::Bool, false),
    field("voice.enabled", "voice", Kind::Bool, false),
    field("voice.language", "voice", Kind::Choice(VOICE_LANGUAGES), false),
    field("notifications.enabled", "notifications", Kind::Bool, false),
    field("notifications.approvals", "notifications", Kind::Bool, false),
    field("notifications.finished", "notifications", Kind::Bool, false),
    field("notifications.failed", "notifications", Kind::Bool, false),
    field("notifications.notices", "notifications", Kind::Bool, false),
    field("notifications.quiet_hours", "notifications", Kind::Hours, false),
    field("notifications.quiet_allow_asks", "notifications", Kind::Bool, false),
    field("notifications.proactive", "notifications", Kind::Bool, false),
    field("initiative.enabled", "initiative", Kind::Bool, false),
    field("initiative.review_times", "initiative", Kind::Times, false),
    field("initiative.daily_usd", "initiative", Kind::Float, false),
];

/// A setting as the UI shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ConfigField {
    /// `section.name`, as in the config file.
    pub key: String,
    /// `model`, `budget`, `tools`, `policy`, `security`, `advanced`, `app`, `voice`,
    /// `notifications` or `initiative`.
    pub group: String,
    /// `text`, `model`, `choice`, `int`, `float`, `bool`, `multi`, `list`, `path`, `shortcut`,
    /// `hours`, `times` or `url`.
    pub kind: String,
    /// The allowed values of a `choice` or `multi`.
    pub options: Vec<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub min: Option<f64>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub max: Option<f64>,
    /// The saved value (null: unset, the default applies).
    #[cfg_attr(test, ts(type = "string | number | boolean | string[] | null"))]
    pub value: Value,
    #[cfg_attr(test, ts(type = "string | number | boolean | string[] | null"))]
    pub default: Value,
    /// A change needs a restart.
    pub restart: bool,
    /// Saved, but not in use yet.
    pub pending: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ConfigView {
    pub path: String,
    /// The file exists; it is created on the first save.
    pub exists: bool,
    pub fields: Vec<ConfigField>,
    /// Models the app knows, for the model picker.
    pub models: Vec<String>,
    /// The same models described for the owner, in the same order.
    pub model_options: Vec<ModelOption>,
    /// Settings saved that wait for a restart.
    pub pending_restart: Vec<String>,
}

/// A model the picker offers, with what tells it apart from the others.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ModelOption {
    pub id: String,
    /// The name people know it by, e.g. `Claude Opus 5.5`.
    pub name: String,
    /// `fable`, `mythos`, `opus`, `sonnet`, `haiku` or `other`.
    pub family: String,
    /// No offered model of the same family has a higher version.
    pub latest: bool,
    /// The default model, the one Kairos is built and tested on.
    pub recommended: bool,
    /// Effort levels it accepts, weakest first; empty when it takes none.
    pub efforts: Vec<String>,
    /// Kairos can control the screen with it.
    pub screen: bool,
    /// Its price per token against the recommended model's (2.0 is twice as much). Null when
    /// the price list does not know it; its use is then counted at a high, safe price.
    pub cost_ratio: Option<f64>,
    /// The longest output of one response, when known.
    pub max_output: Option<u32>,
    /// The most input tokens one request may carry (the context window), when known.
    pub context_window: Option<u32>,
    /// A request longer than this many input tokens is billed at a higher rate, when the model
    /// has such a step.
    pub price_step: Option<u32>,
    /// Where the conversation rolls over on this model, by `llm.conversation_context` choice.
    #[cfg_attr(test, ts(type = "Record<string, number>"))]
    pub context_bounds: BTreeMap<String, u64>,
    /// Long work is summarized on the server, so `llm.compact_at_tokens` applies.
    pub compaction: bool,
    /// A declined request is retried on another model, so `llm.refusal_fallback` applies.
    pub fallbacks: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ConfigChanges {
    /// New values by key. `null` puts the default back.
    #[cfg_attr(test, ts(type = "Record<string, string | number | boolean | string[] | null>"))]
    pub values: BTreeMap<String, Value>,
}

/// Why a change was refused.
#[derive(Debug)]
pub enum ChangeError {
    /// Per-setting messages (Korean), and one for the whole request.
    Invalid { message: String, fields: BTreeMap<String, String> },
    /// The file cannot be read or written.
    File(String),
}

fn lookup<'a>(value: &'a Value, key: &str) -> &'a Value {
    let mut current = value;
    for part in key.split('.') {
        match current.get(part) {
            Some(next) => current = next,
            None => return &Value::Null,
        }
    }
    current
}

/// The running settings with the changes that need a restart held back.
pub fn live_merge(running: &Config, saved: &Config) -> Config {
    let mut merged = saved.clone();
    merged.server.bind = running.server.bind;
    merged.paths = running.paths.clone();
    merged
}

pub fn view(state: &ConfigState) -> ConfigView {
    let saved = serde_json::to_value(&state.saved).unwrap_or(Value::Null);
    let running = serde_json::to_value(&state.running).unwrap_or(Value::Null);
    let defaults = serde_json::to_value(Config::default()).unwrap_or(Value::Null);
    let catalog = kairos_llm::models::current();
    let mut pending_restart = Vec::new();
    let fields = FIELDS
        .iter()
        .map(|def| {
            let value = lookup(&saved, def.key).clone();
            let pending = value != *lookup(&running, def.key);
            if pending && def.restart {
                pending_restart.push(def.key.to_owned());
            }
            let (kind, options, min, max) = match def.kind {
                Kind::Text => ("text", Vec::new(), None, None),
                Kind::Model => ("model", Vec::new(), None, None),
                Kind::Choice(list) => ("choice", strings(list), None, None),
                Kind::Int { min, max } => ("int", Vec::new(), Some(min as f64), Some(max as f64)),
                Kind::Float => ("float", Vec::new(), None, None),
                Kind::Bool => ("bool", Vec::new(), None, None),
                Kind::Multi(list) => ("multi", strings(list), None, None),
                Kind::List => ("list", Vec::new(), None, None),
                Kind::Path => ("path", Vec::new(), None, None),
                Kind::Shortcut => ("shortcut", Vec::new(), None, None),
                Kind::Hours => ("hours", Vec::new(), None, None),
                Kind::Times => ("times", Vec::new(), None, None),
            };
            ConfigField {
                key: def.key.to_owned(),
                group: def.group.to_owned(),
                kind: kind.to_owned(),
                options,
                min,
                max,
                value,
                default: lookup(&defaults, def.key).clone(),
                restart: def.restart,
                pending,
            }
        })
        .collect();
    ConfigView {
        path: state.path.display().to_string(),
        exists: state.path.is_file(),
        fields,
        models: catalog.offered(),
        model_options: model_options(&catalog),
        pending_restart,
    }
}

/// The offered models of `catalog`, described for the picker.
pub(crate) fn model_options(catalog: &Catalog) -> Vec<ModelOption> {
    let recommended = Config::default().llm.model;
    let price = |id: &str| kairos_llm::pricing::price_for(id).map(|p| p.input + p.output);
    let base = price(&recommended).filter(|base| *base > 0.0);
    let offered: Vec<&Model> = catalog.offered().iter().filter_map(|id| catalog.get(id)).collect();
    let versions: Vec<(String, Vec<u32>)> =
        offered.iter().map(|model| family_version(&model.id)).collect();
    offered
        .iter()
        .zip(&versions)
        .map(|(model, (family, version))| ModelOption {
            id: model.id.clone(),
            name: model.name.clone(),
            family: family.clone(),
            latest: family == "other"
                || !versions.iter().any(|(other, newer)| other == family && newer > version),
            recommended: model.id == recommended,
            efforts: strings(&model.efforts),
            screen: model.computer_toolset,
            cost_ratio: price(&model.id)
                .zip(base)
                .map(|(price, base)| (price / base * 1000.0).round() / 1000.0),
            max_output: model.max_output,
            context_window: model.max_input,
            price_step: model.price_step,
            context_bounds: CONTEXTS
                .iter()
                .zip(CONTEXT_CHOICES)
                .map(|(name, choice)| ((*name).to_owned(), crate::desk::roll_at(choice, model)))
                .collect(),
            compaction: model.compaction,
            fallbacks: model.fallbacks,
        })
        .collect()
}

/// The family and version in an id such as `claude-opus-4-5-20251101`: `opus` and `[4, 5]`.
/// An id of another shape is family `other` with no version.
fn family_version(id: &str) -> (String, Vec<u32>) {
    const FAMILIES: [&str; 5] = ["fable", "mythos", "opus", "sonnet", "haiku"];
    let mut parts = id.strip_prefix("claude-").unwrap_or(id).split('-');
    let family = parts.next().unwrap_or_default();
    if !FAMILIES.contains(&family) {
        return ("other".to_owned(), Vec::new());
    }
    // A dated snapshot ends in an eight-digit date, which is not part of the version.
    let version =
        parts.map_while(|part| part.parse::<u32>().ok().filter(|_| part.len() < 8)).collect();
    (family.to_owned(), version)
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|item| (*item).to_owned()).collect()
}

/// Checks one value against its kind. `None` means "unset" (the default).
fn check(def: &Field, value: &Value) -> Result<Option<Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let bad = |message: &str| Err(message.to_owned());
    match def.kind {
        Kind::Text | Kind::Model => {
            let Some(text) = value.as_str() else { return bad("글자로 입력 필요.") };
            let text = text.trim();
            if text.is_empty() {
                return bad("값 입력 필요.");
            }
            if text.chars().count() > 200 {
                return bad("200자까지 입력 가능.");
            }
            if matches!(def.kind, Kind::Model)
                && !text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '/'))
            {
                return bad("모델 이름에는 영문, 숫자, - . _ : 만 사용 가능.");
            }
            // The model that runs the desk and jobs needs a request Kairos can build.
            if def.key == "llm.model" && !kairos_llm::models::find(text).serves() {
                return bad("이 모델은 Kairos가 지원하지 않음. 목록에서 선택.");
            }
            Ok(Some(json!(text)))
        }
        Kind::Choice(options) => match value.as_str() {
            Some(text) if options.contains(&text) => Ok(Some(value.clone())),
            _ => bad("목록에 있는 값 선택 필요."),
        },
        Kind::Int { min, max } => match value.as_i64() {
            Some(number) if (min..=max).contains(&number) => Ok(Some(value.clone())),
            Some(_) => Err(format!("{min} 이상 {max} 이하만 가능.")),
            None => bad("정수 입력 필요."),
        },
        Kind::Float => match value.as_f64() {
            Some(number) if number.is_finite() && number > 0.0 => Ok(Some(json!(number))),
            _ => bad("0보다 큰 숫자 입력 필요."),
        },
        Kind::Bool => {
            if value.is_boolean() {
                Ok(Some(value.clone()))
            } else {
                bad("켜짐 또는 꺼짐만 가능.")
            }
        }
        Kind::Multi(options) => {
            let Some(items) = value.as_array() else { return bad("목록 형식 필요.") };
            let mut chosen = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(text) if options.contains(&text) => {
                        if !chosen.contains(&json!(text)) {
                            chosen.push(json!(text));
                        }
                    }
                    _ => return bad("목록에 있는 값만 선택 가능."),
                }
            }
            Ok(Some(Value::Array(chosen)))
        }
        Kind::List => {
            let Some(items) = value.as_array() else { return bad("목록 형식 필요.") };
            let mut kept = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else { return bad("글자로 입력 필요.") };
                let text = text.trim();
                if text.chars().count() > 100 {
                    return bad("항목은 100자까지 입력 가능.");
                }
                if !text.is_empty() && !kept.contains(&json!(text)) {
                    kept.push(json!(text));
                }
            }
            if kept.len() > 100 {
                return bad("항목은 100개까지 입력 가능.");
            }
            Ok(Some(Value::Array(kept)))
        }
        Kind::Path => {
            let Some(text) = value.as_str() else { return bad("글자로 입력 필요.") };
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            if text.chars().count() > 500 || text.contains('\0') {
                return bad("경로가 올바르지 않음.");
            }
            Ok(Some(json!(text)))
        }
        Kind::Shortcut => {
            let Some(text) = value.as_str() else { return bad("글자로 입력 필요.") };
            // Empty is kept as empty: it turns the shortcut off, which is not the default.
            match kairos_core::notify::parse_shortcut(text) {
                Ok(canonical) => Ok(Some(json!(canonical))),
                Err(_) => bad(SHORTCUT_HELP),
            }
        }
        Kind::Hours => {
            let Some(text) = value.as_str() else { return bad("글자로 입력 필요.") };
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            match kairos_core::notify::QuietHours::parse(text) {
                Ok(_) => {
                    let normalized: Vec<&str> = text.split('-').map(str::trim).collect();
                    Ok(Some(json!(normalized.join("-"))))
                }
                Err(_) => bad(HOURS_HELP),
            }
        }
        Kind::Times => {
            let Some(items) = value.as_array() else { return bad("목록 형식 필요.") };
            let mut times = Vec::new();
            for item in items {
                let text = item.as_str().map(str::trim).unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                let Some(time) = kairos_core::config::parse_review_time(text) else {
                    return bad(TIMES_HELP);
                };
                times.push(time);
            }
            times.sort();
            times.dedup();
            if times.len() > kairos_core::config::MAX_REVIEW_TIMES {
                return Err(format!(
                    "시간은 {}개까지 입력 가능.",
                    kairos_core::config::MAX_REVIEW_TIMES
                ));
            }
            // Empty is kept as empty: it turns the reviews off, which is not the default.
            let times: Vec<String> = times.iter().map(|t| t.format("%H:%M").to_string()).collect();
            Ok(Some(json!(times)))
        }
    }
}

const SHORTCUT_HELP: &str = "단축키 형식이 올바르지 않음. Ctrl, Alt, Shift, Win 중 하나 이상과 키 하나를 함께 입력 (예: Ctrl+Alt+Space). Esc는 사용 불가.";
const HOURS_HELP: &str = "시간은 시작-끝 형식으로 입력 (예: 22:00-08:00). 시작과 끝은 달라야 함.";
const TIMES_HELP: &str = "시간은 시:분 형식으로 입력 (예: 09:00).";

/// Korean message for a problem `Config::issues` found.
fn issue_message(key: &str, english: &str) -> String {
    match key {
        "llm.model" => "모델 이름 입력 필요.".to_owned(),
        "llm.max_tokens" => "1 이상 128000 이하만 가능.".to_owned(),
        "llm.compact_at_tokens" => "0(끄기) 또는 50000 이상만 가능.".to_owned(),
        "tools.mcp_timeout_secs" | "tools.shell_timeout_secs" => {
            "1 이상 3600 이하만 가능.".to_owned()
        }
        "tools.max_images" => "2 이상만 가능.".to_owned(),
        "mcp.servers" => "연결 설정이 올바르지 않음.".to_owned(),
        "app.quick_shortcut" => SHORTCUT_HELP.to_owned(),
        "notifications.quiet_hours" => HOURS_HELP.to_owned(),
        "budget.per_task_usd" if english.contains("must not exceed") => {
            "한 일 한도는 하루 한도보다 클 수 없음.".to_owned()
        }
        "budget.daily_usd" | "budget.per_task_usd" | "initiative.daily_usd" => {
            "0보다 큰 숫자 입력 필요.".to_owned()
        }
        "initiative.review_times" => TIMES_HELP.to_owned(),
        _ => "값이 올바르지 않음.".to_owned(),
    }
}

/// Checks `changes`, writes them into the config file at `state.path`
/// (created when missing) and returns the new settings.
pub fn save(state: &ConfigState, changes: &ConfigChanges) -> Result<Config, ChangeError> {
    let mut problems = BTreeMap::new();
    let mut edits: Vec<(&str, Option<Value>)> = Vec::new();
    for (key, value) in &changes.values {
        let Some(def) = FIELDS.iter().find(|def| def.key == key) else {
            problems.insert(key.clone(), "변경 불가 설정.".to_owned());
            continue;
        };
        match check(def, value) {
            Ok(checked) => edits.push((def.key, checked)),
            Err(message) => {
                problems.insert(key.clone(), message);
            }
        }
    }
    if !problems.is_empty() {
        return Err(ChangeError::Invalid {
            message: "설정 값 확인 필요.".to_owned(),
            fields: problems,
        });
    }

    let borrowed: Vec<config_edit::Edit<'_>> =
        edits.iter().map(|(key, value)| (*key, value.as_ref())).collect();
    rewrite(state, |existing| config_edit::apply(existing, &borrowed))
}

/// Changes the config file text with `edit` (given the current text, empty
/// when there is no file), checks the result and writes it. Returns the new settings.
pub fn rewrite(
    state: &ConfigState,
    edit: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Config, ChangeError> {
    let invalid = |fields: BTreeMap<String, String>| ChangeError::Invalid {
        message: "설정 값 확인 필요.".to_owned(),
        fields,
    };
    let existing = match fs::read_to_string(&state.path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(ChangeError::File(format!("설정 파일 읽기 불가: {error}")));
        }
    };
    let text = edit(&existing).map_err(|error| {
        ChangeError::File(format!("설정 파일 수정 불가. 파일 형식 확인 필요: {error}"))
    })?;
    let config = match Config::from_toml_str(&text) {
        Ok(config) => config,
        Err(kairos_core::config::ConfigTextError::Invalid(_)) => {
            // Name the setting for every problem the new values cause.
            let fields = Config::issues_in_toml_str(&text)
                .into_iter()
                .map(|issue| (issue.key.to_owned(), issue_message(issue.key, &issue.message)))
                .collect();
            return Err(invalid(fields));
        }
        Err(kairos_core::config::ConfigTextError::Parse(error)) => {
            return Err(ChangeError::File(format!("설정 파일에 읽을 수 없는 값 있음: {error}")));
        }
    };
    write_atomic(&state.path, &text)
        .map_err(|error| ChangeError::File(format!("설정 파일 저장 실패: {error}")))?;
    Ok(config)
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = std::path::PathBuf::from(temporary);
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)?;
    kairos_tools::trust::note_write(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use kairos_llm::models::ApiModel;
    use serde_json::json;

    use super::*;

    fn option<'a>(options: &'a [ModelOption], id: &str) -> &'a ModelOption {
        options.iter().find(|option| option.id == id).unwrap_or_else(|| panic!("no {id}"))
    }

    #[test]
    fn review_times_are_tidied_and_an_empty_list_turns_reviews_off() {
        let def = FIELDS.iter().find(|def| def.key == "initiative.review_times").expect("field");
        assert_eq!(
            check(def, &json!(["14:00", "9:05", " ", "09:05"])),
            Ok(Some(json!(["09:05", "14:00"])))
        );
        assert_eq!(check(def, &json!([])), Ok(Some(json!([]))), "kept as off, not the default");
        assert_eq!(check(def, &Value::Null), Ok(None));
        assert!(check(def, &json!(["25:00"])).is_err());
        assert!(check(def, &json!("09:00")).is_err());
        let many: Vec<String> = (8..16).map(|h| format!("{h:02}:00")).collect();
        assert!(check(def, &json!(many)).is_err());
        let cap = FIELDS.iter().find(|def| def.key == "initiative.daily_usd").expect("field");
        assert!(check(cap, &json!(0)).is_err());
    }

    #[test]
    fn the_context_choices_are_spelled_as_the_config_file_spells_them() {
        for (name, choice) in CONTEXTS.iter().zip(CONTEXT_CHOICES) {
            let text = format!("[llm]\nconversation_context = \"{name}\"\n");
            let config = Config::from_toml_str(&text).expect("a known choice");
            assert_eq!(config.llm.conversation_context, choice);
        }
        assert_eq!(CONTEXTS.len(), CONTEXT_CHOICES.len());
        let default = Config::default().llm.conversation_context;
        assert_eq!(default, CONTEXT_CHOICES[0], "the first option is the default");
    }

    #[test]
    fn ids_name_their_family_and_version_without_the_date() {
        assert_eq!(family_version("claude-opus-5-5"), ("opus".to_owned(), vec![5, 5]));
        assert_eq!(family_version("claude-sonnet-5"), ("sonnet".to_owned(), vec![5]));
        assert_eq!(family_version("claude-haiku-4-5-20251001"), ("haiku".to_owned(), vec![4, 5]));
        assert_eq!(family_version("claude-3-5-sonnet-20241022"), ("other".to_owned(), vec![]));
        assert_eq!(family_version("my-model"), ("other".to_owned(), vec![]));
    }

    #[test]
    fn options_describe_the_offered_models_from_the_table_and_the_price_list() {
        let catalog = Catalog::builtin();
        let options = model_options(&catalog);
        let ids: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, catalog.offered(), "same models, same order");

        let opus = option(&options, "claude-opus-5-5");
        assert!(opus.recommended && opus.latest && opus.screen);
        assert_eq!(opus.name, "Claude Opus 5.5");
        assert_eq!(opus.cost_ratio, Some(1.0));
        assert_eq!(opus.efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert!(opus.compaction && opus.fallbacks);
        assert_eq!(opus.context_window, Some(1_000_000));
        assert_eq!(opus.price_step, None);
        let bounds = |option: &ModelOption| {
            CONTEXTS
                .iter()
                .map(|name| option.context_bounds.get(*name).copied())
                .collect::<Vec<_>>()
        };
        assert_eq!(bounds(opus), [Some(150_000), Some(400_000), Some(850_000)]);
        let haiku = option(&options, "claude-haiku-5-5");
        assert_eq!(haiku.price_step, Some(100_000));
        assert_eq!(bounds(haiku), [Some(90_000), Some(400_000), Some(850_000)]);

        assert_eq!(option(&options, "claude-fable-5-2").cost_ratio, Some(2.0));
        assert_eq!(option(&options, "claude-sonnet-5-5").cost_ratio, Some(0.5));
        assert_eq!(option(&options, "claude-haiku-5-5").cost_ratio, Some(0.025));
        assert!(!option(&options, "claude-haiku-5-5").fallbacks);

        let older = option(&options, "claude-opus-4-6");
        assert!(!older.latest && !older.recommended && !older.screen);
        assert_eq!(older.efforts, ["low", "medium", "high", "max"], "no xhigh on this one");
        assert!(!option(&options, "claude-sonnet-5").latest);
        assert!(option(&options, "claude-sonnet-5-5").latest);
        let latest: Vec<&str> =
            options.iter().filter(|option| option.latest).map(|o| o.id.as_str()).collect();
        assert_eq!(
            latest,
            ["claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );
        // Verified-only and unservable rows are not offered at all.
        assert!(!ids.contains(&"claude-mythos-5-2") && !ids.contains(&"claude-haiku-4-5"));
    }

    #[test]
    fn a_model_only_the_api_knows_has_no_price_and_can_be_the_newest_of_its_family() {
        let api: Vec<ApiModel> = ["claude-opus-5-5", "claude-opus-9"]
            .iter()
            .filter_map(|id| ApiModel::from_json(&json!({"id": id, "display_name": id})))
            .collect();
        let options = model_options(&Catalog::builtin().with_api(&api));
        let new = option(&options, "claude-opus-9");
        assert!(new.latest && !new.recommended);
        assert_eq!(new.cost_ratio, None, "the price list does not know it");
        assert!(!option(&options, "claude-opus-5-5").latest);
    }
}
