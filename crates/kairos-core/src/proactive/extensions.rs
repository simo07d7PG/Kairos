//! Extensions: what Kairos adds to itself when he asks for a view, a recurring task or a way of
//! working (`extensions.json` in the data directory, with its change history). Nothing here is
//! code: an extension is data that the app renders or runs with what it already has.
//!
//! - **Panel** (화면 카드): blocks from a fixed set (heading, text, list, table, stats, progress,
//!   chart, buttons) over read-only sources the host resolves without the model (goals,
//!   promises, suggestions, spend, file names in his own folders, notes by topic, values written
//!   in the spec), and optionally rows the model is asked for when he presses 새로 고침.
//!   Buttons only send fixed words into the thread as his, or open a view of the app.
//! - **Automation** (자동화): promises on a time rule or a probe, with one fixed instruction;
//!   adding it makes the promises through the promise store, removing it cancels them.
//! - **Skill** (배운 방법): text-only instructions, kept through the skill store.
//!
//! The model only drafts (`build_extension`); a draft is kept until he answers it and nothing
//! becomes an extension until he presses 추가 on the PC. Every version is kept, so any earlier
//! one can be restored, and a deleted extension waits in `removed` to be brought back.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{
    Origin, StoreError, block,
    followups::{self, Probe},
    journal::Journal,
    one_line, read_json,
    schedule::Rule,
    with_lock, write_json,
};

pub const FILE: &str = "extensions.json";
/// Extensions kept at a time (deleted ones aside).
pub const MAX_EXTENSIONS: usize = 20;
/// The largest spec of a panel or an automation, as JSON.
pub const MAX_SPEC_BYTES: usize = 16 * 1024;
pub const MAX_NAME_CHARS: usize = 40;
pub const MAX_WHY_CHARS: usize = 300;
pub const MAX_BLOCKS: usize = 12;
pub const MAX_SOURCES: usize = 8;
/// Rows a block shows, and rows a static or model source holds.
pub const MAX_ROWS: usize = 20;
pub const MAX_HEADING_CHARS: usize = 80;
pub const MAX_TEXT_CHARS: usize = 500;
pub const MAX_LABEL_CHARS: usize = 40;
pub const MAX_BUTTON_CHARS: usize = 20;
/// The longest value a row or a block holds.
pub const MAX_CELL_CHARS: usize = 200;
pub const MAX_COLUMNS: usize = 5;
pub const MAX_STATS: usize = 6;
pub const MAX_BUTTONS: usize = 3;
/// Fields a static or model row has at most.
pub const MAX_FIELDS: usize = 6;
pub const MAX_FIELD_CHARS: usize = 24;
pub const MAX_ASK_CHARS: usize = 500;
pub const MAX_SEND_CHARS: usize = 300;
pub const MAX_PATTERN_CHARS: usize = 100;
pub const MAX_TOPIC_CHARS: usize = 60;
pub const MAX_SPEND_DAYS: u32 = 31;
/// Points a chart shows at most.
pub const MAX_POINTS: usize = 31;
pub const MAX_TRIGGERS: usize = 3;
pub const MAX_INSTRUCTION_CHARS: usize = 1000;
/// Versions kept of one extension; the oldest go first.
pub const MAX_VERSIONS: usize = 20;
/// Deleted extensions kept to bring back.
pub const MAX_REMOVED: usize = 20;
/// An unanswered draft lapses after this many days.
pub const DRAFT_LAPSE_DAYS: i64 = 3;
const MAX_DRAFTS: usize = 40;

/// The views of the app a button may open.
pub const VIEWS: &[&str] = &[
    "today",
    "memory",
    "extensions",
    "usage",
    "budget",
    "initiative",
    "held",
    "permissions",
    "connections",
];

/// The fields of each source the host resolves.
pub const GOAL_FIELDS: &[&str] = &["id", "text", "span", "until"];
pub const PROMISE_FIELDS: &[&str] = &["id", "what", "next", "every", "watch"];
pub const SUGGESTION_FIELDS: &[&str] = &["id", "title", "why", "state", "at"];
pub const SPEND_FIELDS: &[&str] = &["date", "won", "usd"];
pub const FILE_FIELDS: &[&str] = &["name", "size", "modified", "age_days"];
pub const NOTE_FIELDS: &[&str] = &["text", "date", "topic"];

const BLOCK_TYPES: &str = "heading, text, list, table, stats, progress, chart or buttons";
const SOURCE_KINDS: &str = "goals, promises, suggestions, spend, files, notes, static or model";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Panel,
    Automation,
    Skill,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "panel" => Some(Self::Panel),
            "automation" => Some(Self::Automation),
            "skill" => Some(Self::Skill),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Automation => "automation",
            Self::Skill => "skill",
        }
    }
}

// ----- the spec ---------------------------------------------------------------------------

/// One value of a row: a number or a short text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Number(f64),
    Text(String),
}

pub type Row = BTreeMap<String, Cell>;

/// Where a panel's rows come from. Every source only reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Goals,
    Promises,
    Suggestions,
    /// The spend ledger's last `days` days.
    Spend {
        days: u32,
    },
    /// Names, sizes and dates of the files in one of his folders whose names match `pattern`.
    Files {
        folder: String,
        pattern: String,
        recursive: bool,
    },
    /// The notes kept under one topic.
    Notes {
        topic: String,
    },
    /// Rows written in the spec.
    Static {
        rows: Vec<Row>,
    },
    /// Rows the model is asked for when he presses 새로 고침.
    Model {
        ask: String,
        fields: Vec<String>,
    },
}

impl Source {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Goals => "goals",
            Self::Promises => "promises",
            Self::Suggestions => "suggestions",
            Self::Spend { .. } => "spend",
            Self::Files { .. } => "files",
            Self::Notes { .. } => "notes",
            Self::Static { .. } => "static",
            Self::Model { .. } => "model",
        }
    }

    /// The fields its rows have.
    pub fn fields(&self) -> Vec<String> {
        let fixed = |list: &[&str]| list.iter().map(|f| (*f).to_owned()).collect();
        match self {
            Self::Goals => fixed(GOAL_FIELDS),
            Self::Promises => fixed(PROMISE_FIELDS),
            Self::Suggestions => fixed(SUGGESTION_FIELDS),
            Self::Spend { .. } => fixed(SPEND_FIELDS),
            Self::Files { .. } => fixed(FILE_FIELDS),
            Self::Notes { .. } => fixed(NOTE_FIELDS),
            Self::Static { rows } => {
                let all: BTreeSet<&String> = rows.iter().flat_map(|row| row.keys()).collect();
                all.into_iter().cloned().collect()
            }
            Self::Model { fields, .. } => fields.clone(),
        }
    }

    /// Whether `field` always holds a number.
    fn numeric(&self, field: &str) -> Option<bool> {
        match self {
            Self::Spend { .. } => Some(matches!(field, "won" | "usd")),
            Self::Files { .. } => Some(matches!(field, "size" | "age_days")),
            Self::Static { rows } => Some(
                rows.iter()
                    .filter_map(|row| row.get(field))
                    .all(|cell| matches!(cell, Cell::Number(_))),
            ),
            Self::Model { .. } => None,
            _ => Some(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agg {
    Count,
    Sum,
    Min,
    Max,
    First,
}

impl Agg {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "count" => Some(Self::Count),
            "sum" => Some(Self::Sum),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "first" => Some(Self::First),
            _ => None,
        }
    }
}

/// A value a block shows: written in the spec, or taken from a source's rows.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Number(f64),
    Text(String),
    Of { source: String, agg: Agg, field: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
}

impl ChartKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Line => "line",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub field: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub label: String,
    pub value: Val,
}

/// What a button does: his fixed words into the thread, or a view of the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send(String),
    Open(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub label: String,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading {
        text: String,
    },
    Text {
        text: String,
    },
    List {
        source: String,
        text: String,
        meta: Option<String>,
        limit: usize,
        empty: Option<String>,
    },
    Table {
        source: String,
        columns: Vec<Column>,
        limit: usize,
        empty: Option<String>,
    },
    Stats {
        items: Vec<Stat>,
    },
    Progress {
        label: String,
        value: Val,
        max: Val,
    },
    Chart {
        source: String,
        kind: ChartKind,
        x: String,
        y: String,
        limit: usize,
        unit: Option<String>,
    },
    Buttons {
        items: Vec<Button>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PanelSpec {
    pub sources: BTreeMap<String, Source>,
    pub blocks: Vec<Block>,
}

impl PanelSpec {
    /// Whether 새로 고침 asks the model for rows.
    pub fn refreshable(&self) -> bool {
        self.sources.values().any(|source| matches!(source, Source::Model { .. }))
    }
}

/// When an automation runs: a time rule, a probe, or both.
#[derive(Debug, Clone, PartialEq)]
pub struct Trigger {
    pub every: Option<Rule>,
    pub until: Option<DateTime<Utc>>,
    pub probe: Option<Probe>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutomationSpec {
    /// What Kairos does each time, standing on its own (his words).
    pub instruction: String,
    pub triggers: Vec<Trigger>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSpec {
    pub name: String,
    pub description: String,
    pub content: String,
}

/// A checked spec.
#[derive(Debug, Clone, PartialEq)]
pub enum Spec {
    Panel(PanelSpec),
    Automation(AutomationSpec),
    Skill(SkillSpec),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPanel {
    #[serde(default)]
    sources: BTreeMap<String, Value>,
    blocks: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawText {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawList {
    source: String,
    text: String,
    #[serde(default)]
    meta: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    empty: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawColumn {
    field: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    source: String,
    columns: Vec<RawColumn>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    empty: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStat {
    label: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStats {
    items: Vec<RawStat>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProgress {
    label: String,
    value: Value,
    max: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChart {
    source: String,
    kind: String,
    x: String,
    y: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    unit: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawButton {
    label: String,
    #[serde(default)]
    send: Option<String>,
    #[serde(default)]
    open: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawButtons {
    items: Vec<RawButton>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRef {
    source: String,
    agg: String,
    #[serde(default)]
    field: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNothing {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpend {
    #[serde(default)]
    days: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFiles {
    folder: String,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    recursive: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNotes {
    topic: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStatic {
    rows: Vec<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModel {
    ask: String,
    fields: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAutomation {
    instruction: String,
    triggers: Vec<RawTrigger>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrigger {
    #[serde(default)]
    every: Option<Value>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    probe: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSkill {
    name: String,
    description: String,
    content: String,
}

/// An object tagged by `tag` (`"type": "table"`): the tag and the object with it taken out.
fn tagged(value: &Value, tag: &str, at: &str) -> Result<(String, Value), String> {
    let Some(object) = value.as_object() else {
        return Err(format!("{at}: must be an object with `{tag}`"));
    };
    let Some(name) = object.get(tag).and_then(Value::as_str) else {
        return Err(format!("{at}: needs `{tag}`"));
    };
    let mut rest = object.clone();
    rest.remove(tag);
    Ok((name.to_owned(), Value::Object(rest)))
}

fn parse<T: DeserializeOwned>(value: Value, at: &str) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("{at}: {error}"))
}

/// Text that is shown as text: one line, no markup or script.
fn plain(text: &str, max: usize, at: &str) -> Result<String, String> {
    let line = one_line(text, usize::MAX);
    if line.is_empty() {
        return Err(format!("{at}: must not be empty"));
    }
    plain_checks(&line, max, at)?;
    Ok(line)
}

/// Like [`plain`], keeping line breaks.
fn plain_block(text: &str, max: usize, at: &str) -> Result<String, String> {
    let kept = block(text, usize::MAX);
    if kept.is_empty() {
        return Err(format!("{at}: must not be empty"));
    }
    plain_checks(&kept, max, at)?;
    Ok(kept)
}

fn plain_checks(text: &str, max: usize, at: &str) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("{at}: at most {max} characters"));
    }
    let lower = text.to_lowercase();
    if ["<script", "<iframe", "<style", "javascript:", "<img", "onerror="]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return Err(format!("{at}: plain text only; no HTML, CSS or scripts"));
    }
    Ok(())
}

fn field_name(name: &str, at: &str) -> Result<String, String> {
    let ok = !name.is_empty()
        && name.chars().count() <= MAX_FIELD_CHARS
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "{at}: field `{}` must be lowercase letters, digits and _ (at most {MAX_FIELD_CHARS})",
            one_line(name, 30)
        ))
    }
}

fn cell(value: &Value, at: &str) -> Result<Cell, String> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Cell::Number)
            .ok_or_else(|| format!("{at}: not a usable number")),
        Value::String(text) => {
            let line = one_line(text, usize::MAX);
            plain_checks(&line, MAX_CELL_CHARS, at)?;
            Ok(Cell::Text(line))
        }
        _ => Err(format!("{at}: a value is a string or a number")),
    }
}

fn limit(
    given: Option<usize>,
    default: usize,
    range: (usize, usize),
    at: &str,
) -> Result<usize, String> {
    let value = given.unwrap_or(default);
    let (low, high) = range;
    if (low..=high).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{at}: `limit` must be {low} to {high}"))
    }
}

fn source_of(value: &Value, at: &str) -> Result<Source, String> {
    let (kind, rest) = tagged(value, "kind", at)?;
    Ok(match kind.as_str() {
        "goals" => {
            parse::<RawNothing>(rest, at)?;
            Source::Goals
        }
        "promises" => {
            parse::<RawNothing>(rest, at)?;
            Source::Promises
        }
        "suggestions" => {
            parse::<RawNothing>(rest, at)?;
            Source::Suggestions
        }
        "spend" => {
            let raw: RawSpend = parse(rest, at)?;
            let days = raw.days.unwrap_or(7);
            if !(1..=MAX_SPEND_DAYS).contains(&days) {
                return Err(format!("{at}: `days` must be 1 to {MAX_SPEND_DAYS}"));
            }
            Source::Spend { days }
        }
        "files" => {
            let raw: RawFiles = parse(rest, at)?;
            let folder = raw.folder.trim().to_owned();
            if folder.is_empty() || !Path::new(&folder).is_absolute() {
                return Err(format!("{at}: `folder` must be an absolute path"));
            }
            let pattern = raw.pattern.unwrap_or_else(|| "*".to_owned()).trim().to_owned();
            if pattern.is_empty()
                || pattern.chars().count() > MAX_PATTERN_CHARS
                || pattern.contains(['/', '\\'])
            {
                return Err(format!(
                    "{at}: `pattern` is one file name with * and ? (no folders, at most \
                     {MAX_PATTERN_CHARS} characters)"
                ));
            }
            Source::Files { folder, pattern, recursive: raw.recursive }
        }
        "notes" => {
            let raw: RawNotes = parse(rest, at)?;
            Source::Notes { topic: plain(&raw.topic, MAX_TOPIC_CHARS, &format!("{at}.topic"))? }
        }
        "static" => {
            let raw: RawStatic = parse(rest, at)?;
            if raw.rows.is_empty() || raw.rows.len() > MAX_ROWS {
                return Err(format!("{at}: `rows` must hold 1 to {MAX_ROWS} rows"));
            }
            let mut rows = Vec::new();
            for (n, raw_row) in raw.rows.iter().enumerate() {
                let here = format!("{at}.rows[{n}]");
                if raw_row.is_empty() || raw_row.len() > MAX_FIELDS {
                    return Err(format!("{here}: 1 to {MAX_FIELDS} fields"));
                }
                let mut row = Row::new();
                for (key, value) in raw_row {
                    row.insert(field_name(key, &here)?, cell(value, &format!("{here}.{key}"))?);
                }
                rows.push(row);
            }
            Source::Static { rows }
        }
        "model" => {
            let raw: RawModel = parse(rest, at)?;
            let ask = plain_block(&raw.ask, MAX_ASK_CHARS, &format!("{at}.ask"))?;
            if raw.fields.is_empty() || raw.fields.len() > MAX_FIELDS {
                return Err(format!("{at}: `fields` must name 1 to {MAX_FIELDS} fields"));
            }
            let mut fields = Vec::new();
            for name in &raw.fields {
                let name = field_name(name, at)?;
                if fields.contains(&name) {
                    return Err(format!("{at}: field `{name}` twice"));
                }
                fields.push(name);
            }
            Source::Model { ask, fields }
        }
        other => {
            return Err(format!(
                "{at}: unknown source kind `{}`; use {SOURCE_KINDS}",
                one_line(other, 30)
            ));
        }
    })
}

/// A source id a block names, with the field it reads, if any, checked against the source.
fn reference<'a>(
    sources: &'a BTreeMap<String, Source>,
    source: &str,
    fields: &[&str],
    at: &str,
) -> Result<&'a Source, String> {
    let Some(found) = sources.get(source) else {
        let known: Vec<&str> = sources.keys().map(String::as_str).collect();
        return Err(format!(
            "{at}: no source `{}`; the sources are: {}",
            one_line(source, 30),
            if known.is_empty() { "none".to_owned() } else { known.join(", ") }
        ));
    };
    let has = found.fields();
    for field in fields {
        if !has.iter().any(|f| f == field) {
            return Err(format!(
                "{at}: `{}` is not a field of source `{source}` ({} has: {})",
                one_line(field, 30),
                found.kind(),
                has.join(", ")
            ));
        }
    }
    Ok(found)
}

fn val(sources: &BTreeMap<String, Source>, value: &Value, at: &str) -> Result<Val, String> {
    match value {
        Value::Object(_) => {
            let raw: RawRef = parse(value.clone(), at)?;
            let agg = Agg::parse(&raw.agg)
                .ok_or_else(|| format!("{at}: `agg` must be count, sum, min, max or first"))?;
            match (agg, raw.field) {
                (Agg::Count, None) => {
                    reference(sources, &raw.source, &[], at)?;
                    Ok(Val::Of { source: raw.source, agg, field: None })
                }
                (Agg::Count, Some(_)) => Err(format!("{at}: `count` takes no `field`")),
                (_, None) => Err(format!("{at}: `{}` needs a `field`", raw.agg)),
                (_, Some(field)) => {
                    let found = reference(sources, &raw.source, &[field.as_str()], at)?;
                    if agg != Agg::First && found.numeric(&field) == Some(false) {
                        return Err(format!("{at}: `{field}` does not hold numbers"));
                    }
                    Ok(Val::Of { source: raw.source, agg, field: Some(field) })
                }
            }
        }
        other => match cell(other, at)? {
            Cell::Number(n) => Ok(Val::Number(n)),
            Cell::Text(text) => Ok(Val::Text(text)),
        },
    }
}

fn optional_text(text: Option<String>, max: usize, at: &str) -> Result<Option<String>, String> {
    text.filter(|t| !t.trim().is_empty()).map(|t| plain(&t, max, at)).transpose()
}

fn block_of(sources: &BTreeMap<String, Source>, value: &Value, at: &str) -> Result<Block, String> {
    let (kind, rest) = tagged(value, "type", at)?;
    Ok(match kind.as_str() {
        "heading" => {
            let raw: RawText = parse(rest, at)?;
            Block::Heading { text: plain(&raw.text, MAX_HEADING_CHARS, &format!("{at}.text"))? }
        }
        "text" => {
            let raw: RawText = parse(rest, at)?;
            Block::Text { text: plain_block(&raw.text, MAX_TEXT_CHARS, &format!("{at}.text"))? }
        }
        "list" => {
            let raw: RawList = parse(rest, at)?;
            let mut fields = vec![raw.text.as_str()];
            fields.extend(raw.meta.as_deref());
            reference(sources, &raw.source, &fields, at)?;
            Block::List {
                limit: limit(raw.limit, 10, (1, MAX_ROWS), at)?,
                empty: optional_text(raw.empty, MAX_LABEL_CHARS, &format!("{at}.empty"))?,
                source: raw.source,
                text: raw.text,
                meta: raw.meta,
            }
        }
        "table" => {
            let raw: RawTable = parse(rest, at)?;
            if raw.columns.is_empty() || raw.columns.len() > MAX_COLUMNS {
                return Err(format!("{at}: `columns` must hold 1 to {MAX_COLUMNS} columns"));
            }
            let fields: Vec<&str> = raw.columns.iter().map(|c| c.field.as_str()).collect();
            reference(sources, &raw.source, &fields, at)?;
            let mut columns = Vec::new();
            for (n, column) in raw.columns.iter().enumerate() {
                columns.push(Column {
                    field: column.field.clone(),
                    label: plain(&column.label, MAX_LABEL_CHARS, &format!("{at}.columns[{n}]"))?,
                });
            }
            Block::Table {
                limit: limit(raw.limit, 10, (1, MAX_ROWS), at)?,
                empty: optional_text(raw.empty, MAX_LABEL_CHARS, &format!("{at}.empty"))?,
                source: raw.source,
                columns,
            }
        }
        "stats" => {
            let raw: RawStats = parse(rest, at)?;
            if raw.items.is_empty() || raw.items.len() > MAX_STATS {
                return Err(format!("{at}: `items` must hold 1 to {MAX_STATS} items"));
            }
            let mut items = Vec::new();
            for (n, item) in raw.items.iter().enumerate() {
                let here = format!("{at}.items[{n}]");
                items.push(Stat {
                    label: plain(&item.label, MAX_LABEL_CHARS, &here)?,
                    value: val(sources, &item.value, &here)?,
                });
            }
            Block::Stats { items }
        }
        "progress" => {
            let raw: RawProgress = parse(rest, at)?;
            let value = val(sources, &raw.value, &format!("{at}.value"))?;
            let max = val(sources, &raw.max, &format!("{at}.max"))?;
            if matches!(value, Val::Text(_)) || matches!(max, Val::Text(_)) {
                return Err(format!("{at}: `value` and `max` are numbers or counts"));
            }
            Block::Progress {
                label: plain(&raw.label, MAX_LABEL_CHARS, &format!("{at}.label"))?,
                value,
                max,
            }
        }
        "chart" => {
            let raw: RawChart = parse(rest, at)?;
            let kind = match raw.kind.as_str() {
                "bar" => ChartKind::Bar,
                "line" => ChartKind::Line,
                _ => return Err(format!("{at}: `kind` must be bar or line")),
            };
            let found = reference(sources, &raw.source, &[&raw.x, &raw.y], at)?;
            if found.numeric(&raw.y) == Some(false) {
                return Err(format!("{at}: `y` must be a field that holds numbers"));
            }
            Block::Chart {
                kind,
                limit: limit(raw.limit, 14, (2, MAX_POINTS), at)?,
                unit: optional_text(raw.unit, 10, &format!("{at}.unit"))?,
                source: raw.source,
                x: raw.x,
                y: raw.y,
            }
        }
        "buttons" => {
            let raw: RawButtons = parse(rest, at)?;
            if raw.items.is_empty() || raw.items.len() > MAX_BUTTONS {
                return Err(format!("{at}: `items` must hold 1 to {MAX_BUTTONS} buttons"));
            }
            let mut items = Vec::new();
            for (n, item) in raw.items.into_iter().enumerate() {
                let here = format!("{at}.items[{n}]");
                let label = plain(&item.label, MAX_BUTTON_CHARS, &format!("{here}.label"))?;
                let action = match (item.send, item.open) {
                    (Some(send), None) => {
                        Action::Send(plain(&send, MAX_SEND_CHARS, &format!("{here}.send"))?)
                    }
                    (None, Some(open)) if VIEWS.contains(&open.as_str()) => Action::Open(open),
                    (None, Some(_)) => {
                        return Err(format!("{here}: `open` must be one of {}", VIEWS.join(", ")));
                    }
                    _ => return Err(format!("{here}: give `send` or `open`, one of them")),
                };
                items.push(Button { label, action });
            }
            Block::Buttons { items }
        }
        other => {
            return Err(format!("{at}: unknown type `{}`; use {BLOCK_TYPES}", one_line(other, 30)));
        }
    })
}

fn panel(spec: &Value) -> Result<PanelSpec, String> {
    let raw: RawPanel = parse(spec.clone(), "spec")?;
    if raw.sources.len() > MAX_SOURCES {
        return Err(format!("spec: at most {MAX_SOURCES} sources"));
    }
    let mut sources = BTreeMap::new();
    for (id, value) in &raw.sources {
        let at = format!("sources.{id}");
        let id = field_name(id, "sources")?;
        sources.insert(id, source_of(value, &at)?);
    }
    if raw.blocks.is_empty() || raw.blocks.len() > MAX_BLOCKS {
        return Err(format!("spec: `blocks` must hold 1 to {MAX_BLOCKS} blocks"));
    }
    let blocks = raw
        .blocks
        .iter()
        .enumerate()
        .map(|(n, value)| block_of(&sources, value, &format!("blocks[{n}]")))
        .collect::<Result<Vec<_>, _>>()?;
    let used: BTreeSet<&str> = blocks.iter().flat_map(block_sources).collect();
    if let Some(unused) = sources.keys().find(|id| !used.contains(id.as_str())) {
        return Err(format!("sources.{unused}: no block uses it; remove it"));
    }
    Ok(PanelSpec { sources, blocks })
}

/// The sources a block reads.
fn block_sources(block: &Block) -> Vec<&str> {
    fn of(value: &Val) -> Option<&str> {
        match value {
            Val::Of { source, .. } => Some(source.as_str()),
            _ => None,
        }
    }
    match block {
        Block::List { source, .. } | Block::Table { source, .. } | Block::Chart { source, .. } => {
            vec![source.as_str()]
        }
        Block::Stats { items } => items.iter().filter_map(|item| of(&item.value)).collect(),
        Block::Progress { value, max, .. } => [of(value), of(max)].into_iter().flatten().collect(),
        Block::Heading { .. } | Block::Text { .. } | Block::Buttons { .. } => Vec::new(),
    }
}

fn automation(spec: &Value, now: DateTime<Utc>, tz: &Tz) -> Result<AutomationSpec, String> {
    let raw: RawAutomation = parse(spec.clone(), "spec")?;
    let instruction = plain_block(&raw.instruction, MAX_INSTRUCTION_CHARS, "spec.instruction")?;
    if raw.triggers.is_empty() || raw.triggers.len() > MAX_TRIGGERS {
        return Err(format!("spec: `triggers` must hold 1 to {MAX_TRIGGERS} triggers"));
    }
    let mut triggers = Vec::new();
    for (n, raw) in raw.triggers.into_iter().enumerate() {
        let at = format!("triggers[{n}]");
        let every = raw
            .every
            .filter(|v| !v.is_null())
            .map(|value| {
                let rule: Rule = parse(value, &format!("{at}.every"))?;
                if matches!(rule, Rule::Once { .. }) {
                    return Err(format!(
                        "{at}.every: an automation repeats; use daily, weekly or interval (for \
                         one time, make a promise with follow_up)"
                    ));
                }
                rule.check(now, tz).map_err(|error| format!("{at}.every: {error}"))?;
                Ok(rule)
            })
            .transpose()?;
        let until = raw
            .until
            .filter(|t| !t.trim().is_empty())
            .map(|text| {
                let until = followups::parse_until(&text, tz)
                    .map_err(|error| format!("{at}.until: {error}"))?;
                if until <= now {
                    return Err(format!("{at}.until: has already passed"));
                }
                Ok(until)
            })
            .transpose()?;
        let probe = raw
            .probe
            .filter(|v| !v.is_null())
            .map(|value| {
                let probe: Probe = parse(value, &format!("{at}.probe"))?;
                match &probe {
                    Probe::Files { folder, pattern, .. } => {
                        if !Path::new(folder.trim()).is_absolute() {
                            return Err(format!("{at}.probe: `folder` must be absolute"));
                        }
                        if pattern.trim().is_empty() || pattern.contains(['/', '\\']) {
                            return Err(format!(
                                "{at}.probe: `pattern` is one file name with * and ?"
                            ));
                        }
                    }
                    Probe::Connector { tool, .. } if !tool.starts_with("mcp__") => {
                        return Err(format!(
                            "{at}.probe: a connector probe names a connected tool (mcp__…)"
                        ));
                    }
                    Probe::Connector { .. } => {}
                }
                Ok(probe)
            })
            .transpose()?;
        if every.is_none() && probe.is_none() {
            return Err(format!("{at}: needs `every`, a `probe`, or both"));
        }
        triggers.push(Trigger { every, until, probe });
    }
    Ok(AutomationSpec { instruction, triggers })
}

fn skill(spec: &Value) -> Result<SkillSpec, String> {
    use kairos_tools::skills;
    let raw: RawSkill = parse(spec.clone(), "spec")?;
    let name = raw.name.trim().to_owned();
    skills::check_name(&name).map_err(|error| {
        format!("spec.name: {}", error.trim_start_matches("Error: ").trim_end_matches('.'))
    })?;
    let description = raw.description.trim().to_owned();
    if description.is_empty()
        || description.chars().any(char::is_control)
        || description.chars().count() > skills::MAX_DESCRIPTION_CHARS
    {
        return Err(format!(
            "spec.description: one line of at most {} characters",
            skills::MAX_DESCRIPTION_CHARS
        ));
    }
    let content = raw.content.trim().to_owned();
    if content.is_empty() || content.len() > skills::MAX_BODY_BYTES {
        return Err(format!("spec.content: text of at most {} KB", skills::MAX_BODY_BYTES / 1024));
    }
    Ok(SkillSpec { name, description, content })
}

/// Checks a spec as the model or the store gives it. The errors are English, for the model.
pub fn check(kind: Kind, spec: &Value, now: DateTime<Utc>, tz: &Tz) -> Result<Spec, String> {
    let size = serde_json::to_string(spec).map(|text| text.len()).unwrap_or(usize::MAX);
    let cap = if kind == Kind::Skill {
        kairos_tools::skills::MAX_BODY_BYTES + 2048
    } else {
        MAX_SPEC_BYTES
    };
    if size > cap {
        return Err(format!("spec: {size} bytes; at most {cap}"));
    }
    match kind {
        Kind::Panel => panel(spec).map(Spec::Panel),
        Kind::Automation => automation(spec, now, tz).map(Spec::Automation),
        Kind::Skill => skill(spec).map(Spec::Skill),
    }
}

/// The name shown for an extension: one line, checked.
pub fn check_name(name: &str) -> Result<String, String> {
    plain(name, MAX_NAME_CHARS, "name")
}

// ----- the store --------------------------------------------------------------------------

/// One version of an extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Version {
    /// 1, 2, 3, ... in the order they were made.
    pub n: u32,
    pub spec: Value,
    #[serde(default)]
    pub why: String,
    /// RFC 3339.
    pub at: String,
    /// The draft it came from (`XD-3`), or the version it restores (`v2`).
    #[serde(default)]
    pub from: String,
    /// Drafted in a session that had read outside content.
    #[serde(default)]
    pub outside: bool,
}

/// Rows the model gave for a source when he pressed 새로 고침.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cached {
    pub rows: Vec<Row>,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    pub id: u64,
    pub kind: Kind,
    pub name: String,
    /// Shown (a panel) or in force (an automation's promises, a skill in the skill store).
    #[serde(default = "on")]
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Oldest first; the last is in force.
    pub versions: Vec<Version>,
    /// An automation's promises while it is in force.
    #[serde(default)]
    pub followups: Vec<u64>,
    /// A skill's name in the skill store while it is in force.
    #[serde(default)]
    pub skill: Option<String>,
    /// Rows of the model's sources, by source id.
    #[serde(default)]
    pub cache: BTreeMap<String, Cached>,
    /// When it was deleted (it waits in `removed`).
    #[serde(default)]
    pub removed_at: Option<String>,
}

fn on() -> bool {
    true
}

impl Extension {
    /// `X-4`.
    pub fn label(&self) -> String {
        format!("X-{}", self.id)
    }

    pub fn current(&self) -> Option<&Version> {
        self.versions.last()
    }

    pub fn spec(&self) -> Value {
        self.current().map(|v| v.spec.clone()).unwrap_or(Value::Null)
    }

    pub fn version(&self) -> u32 {
        self.current().map_or(0, |v| v.n)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    Pending,
    Added,
    Dismissed,
    /// He asked for changes; a new draft follows.
    Revised,
    Lapsed,
}

impl DraftState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Added => "added",
            Self::Dismissed => "dismissed",
            Self::Revised => "revised",
            Self::Lapsed => "lapsed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub id: u64,
    pub kind: Kind,
    pub name: String,
    #[serde(default)]
    pub why: String,
    pub spec: Value,
    /// RFC 3339.
    pub at: String,
    pub state: DraftState,
    /// The extension it would change.
    #[serde(default)]
    pub replaces: Option<u64>,
    /// Made in a session that had read outside content.
    #[serde(default)]
    pub outside: bool,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub answered_at: Option<String>,
    /// The extension it became.
    #[serde(default)]
    pub extension: Option<u64>,
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.with_timezone(&Utc))
}

impl Draft {
    /// `XD-3`.
    pub fn label(&self) -> String {
        format!("XD-{}", self.id)
    }

    /// Whether he can still answer it at `now`.
    pub fn open_at(&self, now: DateTime<Utc>) -> bool {
        self.state == DraftState::Pending
            && parse_time(&self.at).is_none_or(|at| now - at < Duration::days(DRAFT_LAPSE_DAYS))
    }
}

/// A draft as the model gives it, checked by the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDraft {
    pub kind: Kind,
    pub name: String,
    pub why: String,
    pub spec: Value,
    pub replaces: Option<u64>,
}

/// What putting an extension in force made: an automation's promises, a skill's name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub followups: Vec<u64>,
    pub skill: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    next: u64,
    #[serde(default)]
    next_draft: u64,
    #[serde(default)]
    items: Vec<Extension>,
    #[serde(default)]
    removed: Vec<Extension>,
    #[serde(default)]
    drafts: Vec<Draft>,
}

#[derive(Debug, Clone)]
pub struct ExtensionStore {
    path: PathBuf,
    journal: Journal,
}

fn not_open() -> StoreError {
    StoreError::Invalid("this draft is no longer open".to_owned())
}

impl ExtensionStore {
    pub fn new(root: &Path) -> Self {
        Self { path: root.join(FILE), journal: Journal::new(root, "extensions") }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    fn read(&self) -> Stored {
        with_lock(&self.path, || read_json::<Stored>(&self.path))
    }

    fn modify<T>(
        &self,
        change: impl FnOnce(&mut Stored) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        with_lock(&self.path, || {
            let mut stored = read_json::<Stored>(&self.path);
            let out = change(&mut stored)?;
            write_json(&self.path, &stored)?;
            Ok(out)
        })
    }

    /// The extensions he keeps, oldest first.
    pub fn list(&self) -> Vec<Extension> {
        self.read().items
    }

    pub fn get(&self, id: u64) -> Option<Extension> {
        self.list().into_iter().find(|item| item.id == id)
    }

    /// Deleted extensions that can be brought back, newest first.
    pub fn removed(&self) -> Vec<Extension> {
        let mut removed = self.read().removed;
        removed.reverse();
        removed
    }

    pub fn drafts(&self) -> Vec<Draft> {
        self.read().drafts
    }

    pub fn draft(&self, id: u64) -> Option<Draft> {
        self.drafts().into_iter().find(|draft| draft.id == id)
    }

    /// Keeps a draft for his answer. The spec was checked by the caller; a draft that changes
    /// an extension must name one of the same kind.
    pub fn add_draft(
        &self,
        new: NewDraft,
        outside: bool,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Draft, StoreError> {
        let name = check_name(&new.name).map_err(StoreError::Invalid)?;
        let why = one_line(&new.why, MAX_WHY_CHARS);
        let draft = self.modify(|stored| {
            if let Some(target) = new.replaces {
                let found = stored.items.iter().find(|item| item.id == target).ok_or_else(|| {
                    StoreError::Invalid(format!("there is no extension X-{target} to change"))
                })?;
                if found.kind != new.kind {
                    return Err(StoreError::Invalid(format!(
                        "X-{target} is a {}; a change keeps its kind",
                        found.kind.as_str()
                    )));
                }
            } else if stored.items.len() >= MAX_EXTENSIONS {
                return Err(StoreError::Limit(format!(
                    "he keeps {MAX_EXTENSIONS} extensions already; one must go before another is added"
                )));
            }
            stored.next_draft += 1;
            let draft = Draft {
                id: stored.next_draft,
                kind: new.kind,
                name,
                why,
                spec: new.spec,
                at: now.to_rfc3339(),
                state: DraftState::Pending,
                replaces: new.replaces,
                outside,
                task: origin.task.clone(),
                answered_at: None,
                extension: None,
            };
            stored.drafts.push(draft.clone());
            trim_drafts(&mut stored.drafts);
            Ok(draft)
        })?;
        self.journal.record(origin, "draft", &draft.label(), None, Some(&draft));
        Ok(draft)
    }

    fn answer_draft(
        &self,
        id: u64,
        state: DraftState,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Draft, StoreError> {
        let (before, after) = self.modify(|stored| {
            let draft =
                stored.drafts.iter_mut().find(|d| d.id == id).ok_or(StoreError::NotFound)?;
            if !draft.open_at(now) {
                return Err(not_open());
            }
            let before = draft.clone();
            draft.state = state;
            draft.answered_at = Some(now.to_rfc3339());
            Ok((before, draft.clone()))
        })?;
        self.journal.record(origin, state.as_str(), &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// He pressed 안 함: nothing is kept.
    pub fn dismiss(
        &self,
        id: u64,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Draft, StoreError> {
        self.answer_draft(id, DraftState::Dismissed, origin, now)
    }

    /// He asked for changes: the draft is answered, and a new one follows.
    pub fn revise(
        &self,
        id: u64,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Draft, StoreError> {
        self.answer_draft(id, DraftState::Revised, origin, now)
    }

    /// Draft `id` as it can be added at `now`: open, and with room for it.
    pub fn addable(&self, id: u64, now: DateTime<Utc>) -> Result<Draft, StoreError> {
        let stored = self.read();
        let draft = stored.drafts.iter().find(|d| d.id == id).ok_or(StoreError::NotFound)?;
        if !draft.open_at(now) {
            return Err(not_open());
        }
        match draft.replaces {
            Some(target) if !stored.items.iter().any(|item| item.id == target) => {
                Err(StoreError::Invalid(format!("X-{target} is no longer kept")))
            }
            None if stored.items.len() >= MAX_EXTENSIONS => {
                Err(StoreError::Limit(format!("at most {MAX_EXTENSIONS} extensions")))
            }
            _ => Ok(draft.clone()),
        }
    }

    /// Keeps draft `id` (he pressed 추가): a new extension, or a new version of the one it
    /// changes, in force with what `applied` made.
    pub fn add(
        &self,
        id: u64,
        applied: Applied,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let stamp = now.to_rfc3339();
        let (draft_before, draft_after, before, after) = self.modify(|stored| {
            let at = stored.drafts.iter().position(|d| d.id == id).ok_or(StoreError::NotFound)?;
            let draft = stored.drafts[at].clone();
            if !draft.open_at(now) {
                return Err(not_open());
            }
            let (before, after) = match draft.replaces {
                Some(target) => {
                    let item = stored.items.iter_mut().find(|item| item.id == target).ok_or_else(
                        || StoreError::Invalid(format!("X-{target} is no longer kept")),
                    )?;
                    let before = item.clone();
                    let n = item.version() + 1;
                    item.versions.push(Version {
                        n,
                        spec: draft.spec.clone(),
                        why: draft.why.clone(),
                        at: stamp.clone(),
                        from: draft.label(),
                        outside: draft.outside,
                    });
                    trim_versions(&mut item.versions);
                    item.name = draft.name.clone();
                    item.enabled = true;
                    item.followups = applied.followups;
                    item.skill = applied.skill;
                    item.updated_at = stamp.clone();
                    (Some(before), item.clone())
                }
                None => {
                    if stored.items.len() >= MAX_EXTENSIONS {
                        return Err(StoreError::Limit(format!(
                            "at most {MAX_EXTENSIONS} extensions"
                        )));
                    }
                    stored.next += 1;
                    let item = Extension {
                        id: stored.next,
                        kind: draft.kind,
                        name: draft.name.clone(),
                        enabled: true,
                        created_at: stamp.clone(),
                        updated_at: stamp.clone(),
                        versions: vec![Version {
                            n: 1,
                            spec: draft.spec.clone(),
                            why: draft.why.clone(),
                            at: stamp.clone(),
                            from: draft.label(),
                            outside: draft.outside,
                        }],
                        followups: applied.followups,
                        skill: applied.skill,
                        cache: BTreeMap::new(),
                        removed_at: None,
                    };
                    stored.items.push(item.clone());
                    (None, item)
                }
            };
            let entry = &mut stored.drafts[at];
            entry.state = DraftState::Added;
            entry.answered_at = Some(stamp.clone());
            entry.extension = Some(after.id);
            Ok((draft, entry.clone(), before, after))
        })?;
        self.journal.record(
            origin,
            "added",
            &draft_after.label(),
            Some(&draft_before),
            Some(&draft_after),
        );
        let action = if before.is_some() { "revise" } else { "add" };
        self.journal.record(origin, action, &after.label(), before.as_ref(), Some(&after));
        Ok(after)
    }

    fn change(
        &self,
        id: u64,
        action: &str,
        origin: &Origin,
        now: DateTime<Utc>,
        edit: impl FnOnce(&mut Extension) -> Result<(), StoreError>,
    ) -> Result<Extension, StoreError> {
        let (before, after) = self.modify(|stored| {
            let item = stored.items.iter_mut().find(|i| i.id == id).ok_or(StoreError::NotFound)?;
            let before = item.clone();
            edit(item)?;
            item.updated_at = now.to_rfc3339();
            Ok((before, item.clone()))
        })?;
        self.journal.record(origin, action, &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Shows or hides a panel, or puts an automation or a skill in force or out of it, with
    /// what that made.
    pub fn set_enabled(
        &self,
        id: u64,
        enabled: bool,
        applied: Applied,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let action = if enabled { "enable" } else { "disable" };
        self.change(id, action, origin, now, |item| {
            item.enabled = enabled;
            item.followups = applied.followups;
            item.skill = applied.skill;
            Ok(())
        })
    }

    /// Makes version `n` the one in force again, as a new version that copies it; `applied`
    /// is what putting it in force made (`None`: it is off, nothing changes).
    pub fn revert(
        &self,
        id: u64,
        n: u32,
        applied: Option<Applied>,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let stamp = now.to_rfc3339();
        self.change(id, "revert", origin, now, |item| {
            let old = item
                .versions
                .iter()
                .find(|v| v.n == n)
                .cloned()
                .ok_or_else(|| StoreError::Invalid(format!("there is no version {n}")))?;
            if item.version() == n {
                return Err(StoreError::Invalid(format!("version {n} is already in force")));
            }
            let next = item.version() + 1;
            item.versions.push(Version {
                n: next,
                spec: old.spec,
                why: old.why,
                at: stamp.clone(),
                from: format!("v{n}"),
                outside: old.outside,
            });
            trim_versions(&mut item.versions);
            if let Some(applied) = applied {
                item.followups = applied.followups;
                item.skill = applied.skill;
            }
            item.cache.clear();
            Ok(())
        })
    }

    /// Keeps the rows the model gave for source `source`.
    pub fn set_cache(
        &self,
        id: u64,
        source: &str,
        rows: Vec<Row>,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let source = source.to_owned();
        self.modify(|stored| {
            let item = stored.items.iter_mut().find(|i| i.id == id).ok_or(StoreError::NotFound)?;
            item.cache.insert(source, Cached { rows, at: now.to_rfc3339() });
            Ok(item.clone())
        })
    }

    /// Deletes an extension: it waits in `removed` to be brought back. The caller took it out
    /// of force first.
    pub fn remove(
        &self,
        id: u64,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let (before, after) = self.modify(|stored| {
            let at = stored.items.iter().position(|i| i.id == id).ok_or(StoreError::NotFound)?;
            let before = stored.items.remove(at);
            let mut after = before.clone();
            after.removed_at = Some(now.to_rfc3339());
            after.enabled = false;
            after.followups.clear();
            after.skill = None;
            stored.removed.push(after.clone());
            let over = stored.removed.len().saturating_sub(MAX_REMOVED);
            stored.removed.drain(..over);
            Ok((before, after))
        })?;
        self.journal.record(origin, "remove", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Brings a deleted extension back, off; the caller puts it in force.
    pub fn restore(
        &self,
        id: u64,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Extension, StoreError> {
        let (before, after) = self.modify(|stored| {
            let at = stored.removed.iter().position(|i| i.id == id).ok_or(StoreError::NotFound)?;
            if stored.items.len() >= MAX_EXTENSIONS {
                return Err(StoreError::Limit(format!("at most {MAX_EXTENSIONS} extensions")));
            }
            let before = stored.removed.remove(at);
            let mut after = before.clone();
            after.removed_at = None;
            after.updated_at = now.to_rfc3339();
            stored.items.push(after.clone());
            stored.items.sort_by_key(|item| item.id);
            Ok((before, after))
        })?;
        self.journal.record(origin, "restore", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Drafts left unanswered too long lapse. Returns them.
    pub fn lapse_drafts(&self, now: DateTime<Utc>) -> Vec<Draft> {
        let stale = self.drafts().iter().any(|d| d.state == DraftState::Pending && !d.open_at(now));
        if !stale {
            return Vec::new();
        }
        let lapsed = self.modify(|stored| {
            let mut lapsed = Vec::new();
            for draft in &mut stored.drafts {
                if draft.state == DraftState::Pending && !draft.open_at(now) {
                    draft.state = DraftState::Lapsed;
                    lapsed.push(draft.clone());
                }
            }
            Ok(lapsed)
        });
        lapsed.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot lapse old extension drafts");
            Vec::new()
        })
    }
}

/// Keeps the newest [`MAX_VERSIONS`] versions.
fn trim_versions(versions: &mut Vec<Version>) {
    let over = versions.len().saturating_sub(MAX_VERSIONS);
    versions.drain(..over);
}

/// Keeps at most [`MAX_DRAFTS`] drafts, dropping the oldest answered ones first.
fn trim_drafts(drafts: &mut Vec<Draft>) {
    while drafts.len() > MAX_DRAFTS {
        match drafts.iter().position(|d| d.state != DraftState::Pending) {
            Some(at) => {
                drafts.remove(at);
            }
            None => {
                drafts.remove(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-25T14:00:00+09:00").expect("time").with_timezone(&Utc)
    }

    fn seoul() -> Tz {
        "Asia/Seoul".parse().expect("zone")
    }

    fn quotes() -> Value {
        json!({
            "sources": {
                "quotes": {"kind": "static", "rows": [
                    {"name": "A사", "due": "12-15", "amount": 1200},
                    {"name": "B사", "due": "12-20", "amount": 800},
                ]},
                "goals": {"kind": "goals"},
            },
            "blocks": [
                {"type": "heading", "text": "견적 마감"},
                {"type": "table", "source": "quotes", "columns": [
                    {"field": "name", "label": "거래처"}, {"field": "due", "label": "마감"},
                ]},
                {"type": "stats", "items": [
                    {"label": "견적", "value": {"source": "quotes", "agg": "count"}},
                    {"label": "합계", "value": {"source": "quotes", "agg": "sum", "field": "amount"}},
                ]},
                {"type": "progress", "label": "목표", "value": {"source": "goals", "agg": "count"}, "max": 3},
                {"type": "chart", "kind": "bar", "source": "quotes", "x": "name", "y": "amount"},
                {"type": "buttons", "items": [
                    {"label": "다시 보기", "send": "견적 마감 다시 정리해 줘"},
                    {"label": "쓴 돈", "open": "usage"},
                ]},
            ],
        })
    }

    fn panel_error(spec: Value) -> String {
        check(Kind::Panel, &spec, now(), &seoul()).expect_err("refused")
    }

    #[test]
    fn a_good_panel_is_accepted_with_every_component() {
        let Spec::Panel(panel) = check(Kind::Panel, &quotes(), now(), &seoul()).expect("panel")
        else {
            panic!("a panel");
        };
        assert_eq!(panel.blocks.len(), 6);
        assert!(!panel.refreshable());
        assert_eq!(panel.sources["quotes"].fields(), ["amount", "due", "name"]);
    }

    #[test]
    fn bad_panels_are_refused_with_the_reason() {
        let mut spec = quotes();
        spec["blocks"][0] = json!({"type": "iframe", "src": "https://example.com"});
        assert!(panel_error(spec).contains("unknown type `iframe`"));

        let mut spec = quotes();
        spec["blocks"][0] = json!({"type": "heading", "text": "x", "style": "color: red"});
        assert!(panel_error(spec).contains("unknown field `style`"));

        let mut spec = quotes();
        spec["blocks"][1]["columns"][0]["field"] = json!("price");
        let error = panel_error(spec);
        assert!(error.contains("`price` is not a field of source `quotes`"), "{error}");

        let mut spec = quotes();
        spec["sources"]["disk"] = json!({"kind": "shell", "command": "dir"});
        assert!(panel_error(spec).contains("unknown source kind `shell`"));

        let mut spec = quotes();
        spec["blocks"][0]["text"] = json!("<script>alert(1)</script>");
        assert!(panel_error(spec).contains("no HTML"));

        let mut spec = quotes();
        spec["blocks"][5]["items"][0] = json!({"label": "열기", "open": "https://example.com"});
        assert!(panel_error(spec).contains("`open` must be one of"));

        let mut spec = quotes();
        let many: Vec<Value> = (0..13).map(|_| json!({"type": "text", "text": "a"})).collect();
        spec["blocks"] = json!(many);
        assert!(panel_error(spec).contains("1 to 12 blocks"));

        let mut spec = quotes();
        spec["blocks"][0]["text"] = json!("가".repeat(MAX_SPEC_BYTES));
        assert!(panel_error(spec).contains("bytes; at most"));

        let mut spec = quotes();
        spec["blocks"][4]["y"] = json!("due");
        assert!(panel_error(spec).contains("holds numbers"));

        let mut spec = quotes();
        spec["sources"]["files"] = json!({"kind": "files", "folder": "Downloads"});
        assert!(panel_error(spec).contains("absolute"));

        let mut spec = quotes();
        spec["sources"]["spare"] = json!({"kind": "goals"});
        assert!(panel_error(spec).contains("no block uses it"));
    }

    #[test]
    fn automations_need_a_repeating_rule_or_a_probe() {
        let good = json!({
            "instruction": "다운로드 폴더의 설치 파일을 보관함으로 옮기고 결과를 알려 줘.",
            "triggers": [{"every": {"kind": "weekly", "days": [1], "time": "09:00"}}],
        });
        let Spec::Automation(spec) =
            check(Kind::Automation, &good, now(), &seoul()).expect("automation")
        else {
            panic!("an automation");
        };
        assert_eq!(spec.triggers.len(), 1);
        let once = json!({"instruction": "x", "triggers": [{"every": {"kind": "once", "at": "2026-12-01T09:00"}}]});
        assert!(check(Kind::Automation, &once, now(), &seoul()).is_err());
        let none = json!({"instruction": "x", "triggers": [{}]});
        assert!(check(Kind::Automation, &none, now(), &seoul()).is_err());
        let shell = json!({"instruction": "x", "triggers": [{"every": {"kind": "daily", "time": "09:00"}}], "command": "rm"});
        assert!(check(Kind::Automation, &shell, now(), &seoul()).is_err());
    }

    #[test]
    fn skills_follow_the_skill_store_rules() {
        let good = json!({"name": "weekly-report", "description": "주간 보고서 쓸 때", "content": "1. 표 없이 문장으로"});
        assert!(check(Kind::Skill, &good, now(), &seoul()).is_ok());
        let bad = json!({"name": "Weekly Report", "description": "x", "content": "y"});
        assert!(check(Kind::Skill, &bad, now(), &seoul()).is_err());
    }

    fn store() -> (tempfile::TempDir, ExtensionStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ExtensionStore::new(dir.path());
        (dir, store)
    }

    fn new_panel(name: &str) -> NewDraft {
        NewDraft {
            kind: Kind::Panel,
            name: name.to_owned(),
            why: "견적 마감을 한눈에".to_owned(),
            spec: quotes(),
            replaces: None,
        }
    }

    #[test]
    fn drafts_become_versions_and_any_version_comes_back() {
        let (dir, store) = store();
        let origin = Origin::claude("desk");
        let first = store.add_draft(new_panel("견적 마감"), false, &origin, now()).expect("draft");
        assert!(store.list().is_empty(), "a draft is not an extension");
        let added = store.add(first.id, Applied::default(), &Origin::user(), now()).expect("added");
        assert_eq!((added.label(), added.version()), ("X-1".to_owned(), 1));
        assert!(store.add(first.id, Applied::default(), &Origin::user(), now()).is_err(), "once");

        let mut change = new_panel("견적 마감 현황");
        change.replaces = Some(added.id);
        change.spec["blocks"][0]["text"] = json!("이번 주 견적");
        let second = store.add_draft(change, true, &origin, now()).expect("draft");
        let changed = store.add(second.id, Applied::default(), &Origin::user(), now()).expect("v2");
        assert_eq!((changed.version(), changed.name.as_str()), (2, "견적 마감 현황"));
        assert!(changed.current().is_some_and(|v| v.outside));

        let back = store.revert(added.id, 1, None, &Origin::user(), now()).expect("revert");
        assert_eq!(back.version(), 3);
        assert_eq!(back.spec()["blocks"][0]["text"], "견적 마감");
        assert!(store.revert(added.id, 3, None, &Origin::user(), now()).is_err(), "in force");

        let gone = store.remove(added.id, &Origin::user(), now()).expect("removed");
        assert!(store.list().is_empty() && gone.removed_at.is_some());
        let again = store.restore(added.id, &Origin::user(), now()).expect("restored");
        assert_eq!(again.versions.len(), 3, "every version came back");
        let reread = ExtensionStore::new(dir.path());
        assert_eq!(reread.list().len(), 1);
        let actions: Vec<String> = store
            .journal()
            .read(20)
            .iter()
            .filter_map(|e| e["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            actions,
            ["draft", "added", "add", "draft", "added", "revise", "revert", "remove", "restore"]
        );
    }

    #[test]
    fn a_dismissed_or_lapsed_draft_keeps_nothing() {
        let (_dir, store) = store();
        let origin = Origin::claude("desk");
        let draft = store.add_draft(new_panel("견적"), false, &origin, now()).expect("draft");
        store.dismiss(draft.id, &Origin::user(), now()).expect("dismissed");
        assert!(store.add(draft.id, Applied::default(), &Origin::user(), now()).is_err());
        assert!(store.list().is_empty());
        let late = store.add_draft(new_panel("견적"), false, &origin, now()).expect("draft");
        let later = now() + Duration::days(DRAFT_LAPSE_DAYS);
        assert!(store.addable(late.id, later).is_err());
        assert_eq!(store.lapse_drafts(later).len(), 1);
        assert!(store.list().is_empty());
    }

    #[test]
    fn at_most_twenty_are_kept() {
        let (_dir, store) = store();
        let origin = Origin::claude("desk");
        for n in 0..MAX_EXTENSIONS {
            let draft = store
                .add_draft(new_panel(&format!("화면 {n}")), false, &origin, now())
                .expect("draft");
            store.add(draft.id, Applied::default(), &Origin::user(), now()).expect("added");
        }
        let refused = store.add_draft(new_panel("하나 더"), false, &origin, now());
        assert!(matches!(refused, Err(StoreError::Limit(_))));
    }

    #[test]
    fn no_file_and_an_old_file_load() {
        let (dir, store) = store();
        assert!(store.list().is_empty() && store.drafts().is_empty());
        std::fs::write(
            dir.path().join(FILE),
            r#"{"items":[{"id":1,"kind":"panel","name":"n","created_at":"2026-11-25T05:00:00Z",
                "updated_at":"2026-11-25T05:00:00Z","versions":[{"n":1,"spec":{},"at":"x"}]}]}"#,
        )
        .expect("write");
        let items = store.list();
        assert!(items[0].enabled && items[0].followups.is_empty() && items[0].cache.is_empty());
    }
}
