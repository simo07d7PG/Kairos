//! Decisions: everything that waits for the owner, one record each in `decisions/` of the data
//! directory. An act that needs his yes (with its exact call, the SHA-256 of its input, its
//! effect, the files it depends on and a 72-hour expiry), a question, or a job's checkpoint.
//!
//! Nothing waits in memory. A run parks the record and goes on (or ends); his answer, read
//! back from here, resumes the work. An approved act the host can run (a command, a connected
//! tool) is run by the host, exactly as stored, once: the record says `executing` on disk
//! before it starts, and a record found `executing` at startup becomes `unknown`, never run
//! again. The cards of earlier versions (`pending/`) are carried over once.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use kairos_core::{agent::Effect, rules::RuleOffer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{events::TaskError, rules_api::Remember};

pub const DIR: &str = "decisions";
/// The folder of the cards of earlier versions.
const LEGACY_DIR: &str = "pending";
/// Who a record belongs to when the desk parked it.
pub const DESK: &str = "desk";
/// An act not decided in this long expires.
pub const EXPIRES_HOURS: i64 = 72;
/// The most of a result kept in a record.
const MAX_RESULT_CHARS: usize = 4000;
/// The most files an act's preconditions name.
const MAX_PRECONDITIONS: usize = 20;

/// A file an act depends on, as it was when the act was parked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Precondition {
    pub path: String,
    pub size: u64,
    /// Seconds since 1970.
    pub mtime: u64,
}

/// What a record asks.
// Records are few and live in one map; boxing the act would only add noise.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ask {
    /// An act that waits for his yes.
    Action {
        /// The tool, exactly as called (`legacy` for a card of an earlier version).
        tool: String,
        /// Its input, exactly as the model sent it.
        #[serde(default)]
        input: Value,
        /// SHA-256 of the tool name and the input.
        #[serde(default)]
        input_sha256: String,
        effect: Effect,
        /// One line: what the call does.
        label: String,
        reasons: Vec<String>,
        #[serde(default)]
        offer: Option<RuleOffer>,
        /// The host runs the stored call once approved; otherwise the run calls it again.
        #[serde(default)]
        stored: bool,
        #[serde(default)]
        preconditions: Vec<Precondition>,
    },
    Question {
        question: String,
    },
    /// A job reached its checkpoint: go on spending, or stop.
    Checkpoint {
        spent_usd: f64,
        /// The amount said aloud, in won.
        won: u64,
    },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waits for him.
    Pending,
    /// He said yes; the act has not run yet (the host is about to, or the run calls it again).
    Approved,
    /// The host is running it now.
    Executing,
    /// It ran and worked.
    Done,
    /// It ran and failed, or did not run because what it depends on changed.
    Failed,
    Denied,
    /// Not decided within 72 hours.
    Expired,
    /// The work it belonged to ended before he answered.
    Superseded,
    /// The app went away while it was running: whether it happened is not known.
    Unknown,
    /// A question he answered (or skipped).
    Answered,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Executing => "executing",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Superseded => "superseded",
            Self::Unknown => "unknown",
            Self::Answered => "answered",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    /// [`DESK`] or the job's id.
    pub owner: String,
    #[serde(flatten)]
    pub ask: Ask,
    pub state: State,
    pub created_at: String,
    /// Acts only.
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<String>,
    /// How it was decided: `card`, `typed`, `grant`, or `closed` (the work ended).
    #[serde(default)]
    pub by: Option<String>,
    /// His answer to a question (`None`: he skipped it).
    #[serde(default)]
    pub answer: Option<String>,
    /// The grant given with the approval, or the grant that covered the act.
    #[serde(default)]
    pub grant: Option<String>,
    /// What he chose to remember for the rest of the job.
    #[serde(default)]
    pub remember: Option<Remember>,
    /// What the act said when it ran (clipped).
    #[serde(default)]
    pub result: Option<String>,
}

impl Record {
    pub fn is_open(&self) -> bool {
        self.state == State::Pending
    }

    /// Approved or running: the work it belongs to waits for the result.
    pub fn in_flight(&self) -> bool {
        matches!(self.state, State::Approved | State::Executing)
            && matches!(self.ask, Ask::Action { stored: true, .. })
    }

    /// `D-7` for an act or a checkpoint, `Q-3` for a question.
    pub fn label(&self) -> String {
        match self.ask {
            Ask::Question { .. } => format!("Q-{}", self.id),
            Ask::Action { .. } | Ask::Checkpoint { .. } => format!("D-{}", self.id),
        }
    }

    pub fn is_question(&self) -> bool {
        matches!(self.ask, Ask::Question { .. })
    }
}

/// SHA-256 of a call: its tool and its input.
pub fn call_sha256(tool: &str, input: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool.as_bytes());
    hasher.update([0]);
    hasher.update(input.to_string().as_bytes());
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now() -> String {
    chrono::Local::now().to_rfc3339()
}

/// What a recognisable act is about to do, in Korean: a sentence for the card's headline and a
/// noun phrase for the line it folds to once answered (`메일을 보내려고 해요`, `메일 보내기`).
/// `None` when the call is not one Kairos recognises; the card then says it generally.
pub fn headline(tool: &str, input: &Value, effect: Effect) -> Option<(String, String)> {
    let pair = |sentence: &str, noun: &str| Some((sentence.to_owned(), noun.to_owned()));
    if tool == "follow_up" {
        return pair("약속을 잡으려고 해요", "약속 잡기");
    }
    if tool == kairos_core::agent::SET_ADDRESS_TOOL {
        return pair("부르는 말을 바꾸려고 해요", "부르는 말 바꾸기");
    }
    if tool == kairos_core::agent::ERASE_HISTORY_TOOL {
        return pair("대화 기록을 지우려고 해요", "대화 기록 지우기");
    }
    // The screen gate: a declared submission, or a click or key the host caught.
    if tool == kairos_core::agent::DECLARE_TOOL {
        return if effect == Effect::Irreversible {
            pair("화면에서 되돌릴 수 없는 일을 하려고 해요", "화면에서 되돌릴 수 없는 일")
        } else {
            pair("화면에서 밖으로 보내려고 해요", "화면에서 보내기")
        };
    }
    if tool == "computer" && input.get("target").is_some() {
        let name = input["target"]["name"].as_str().map(str::trim).filter(|n| !n.is_empty());
        let action = input.get("action").and_then(Value::as_str).unwrap_or("");
        return match name {
            Some(name) => Some((
                format!("화면에서 ‘{name}’ 단추를 누르려고 해요"),
                format!("화면에서 ‘{name}’ 누르기"),
            )),
            None if action.starts_with("key") || action.starts_with("type") => {
                pair("화면에서 Enter로 보내려고 해요", "화면에서 Enter로 보내기")
            }
            None => pair("화면에서 보내는 단추를 누르려고 해요", "화면에서 보내기"),
        };
    }
    let rest = tool.strip_prefix("mcp__")?;
    let (server, name) = rest.split_once("__").unwrap_or(("", rest));
    let (server, name) = (server.to_lowercase(), name.to_lowercase());
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let mail = has(&["mail", "gmail", "outlook"])
        || ["mail", "outlook"].iter().any(|word| server.contains(word))
        || input.get("subject").is_some();
    if effect == Effect::Read {
        return None;
    }
    if has(&["reply"]) && mail {
        pair("메일에 답장하려고 해요", "메일 답장")
    } else if has(&["forward"]) && mail {
        pair("메일을 전달하려고 해요", "메일 전달")
    } else if has(&["draft"]) {
        pair("메일 초안을 만들려고 해요", "메일 초안 만들기")
    } else if has(&["send"]) && mail {
        pair("메일을 보내려고 해요", "메일 보내기")
    } else if has(&["send", "post_message", "postmessage", "reply", "chat"]) {
        pair("메시지를 보내려고 해요", "메시지 보내기")
    } else if has(&["event", "meeting", "calendar", "appointment"]) {
        if has(&["delete", "cancel", "remove"]) {
            pair("일정을 지우려고 해요", "일정 지우기")
        } else if has(&["update", "edit", "move", "patch", "change"]) {
            pair("일정을 바꾸려고 해요", "일정 바꾸기")
        } else {
            pair("일정을 만들려고 해요", "일정 만들기")
        }
    } else if has(&["invite"]) {
        pair("초대를 보내려고 해요", "초대 보내기")
    } else if has(&["upload"]) {
        pair("파일을 올리려고 해요", "파일 올리기")
    } else if has(&["share"]) {
        pair("공유하려고 해요", "공유하기")
    } else if has(&["pay", "purchase", "order", "checkout", "transfer"]) {
        pair("돈을 내거나 보내려고 해요", "결제·송금")
    } else if has(&["delete", "remove", "trash"]) {
        pair("연결된 서비스에서 무언가를 지우려고 해요", "연결된 서비스에서 지우기")
    } else if has(&["publish", "post", "tweet"]) {
        pair("글을 올리려고 해요", "글 올리기")
    } else {
        None
    }
}

fn clip(text: &str) -> String {
    if text.chars().count() <= MAX_RESULT_CHARS {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(MAX_RESULT_CHARS).collect();
    out.push('…');
    out
}

/// The files an act names that exist now, with their size and time: if one changes before he
/// approves, the act does not run.
pub fn preconditions(workdir: &Path, tool: &str, input: &Value) -> Vec<Precondition> {
    let mut words: Vec<String> = Vec::new();
    if matches!(tool, "shell" | "bash") {
        let command = input.get("command").and_then(Value::as_str).unwrap_or("");
        words.extend(command.split_whitespace().map(|w| w.trim_matches(['"', '\'']).to_owned()));
    } else {
        collect_strings(input, &mut words);
    }
    let mut out: Vec<Precondition> = Vec::new();
    for word in words.iter().filter(|w| !w.is_empty() && w.len() < 400) {
        let path = Path::new(word);
        let full = if path.is_absolute() { path.to_path_buf() } else { workdir.join(path) };
        let Ok(meta) = fs::metadata(&full) else { continue };
        if !meta.is_file() || out.iter().any(|p| p.path == full.display().to_string()) {
            continue;
        }
        out.push(Precondition {
            path: full.display().to_string(),
            size: meta.len(),
            mtime: mtime(&meta),
        });
        if out.len() >= MAX_PRECONDITIONS {
            break;
        }
    }
    out
}

fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The first precondition that no longer holds, by its path.
pub fn changed_precondition(preconditions: &[Precondition]) -> Option<String> {
    preconditions.iter().find_map(|p| match fs::metadata(&p.path) {
        Ok(meta) if meta.len() == p.size && mtime(&meta) == p.mtime => None,
        _ => Some(p.path.clone()),
    })
}

pub struct DecisionStore {
    dir: PathBuf,
    items: Mutex<BTreeMap<u64, Record>>,
    /// Records this load found `executing`, until the manager takes them.
    unknown: Mutex<Vec<u64>>,
}

impl DecisionStore {
    /// Reads every record, carrying over the cards of earlier versions once. A record found
    /// `executing` becomes `unknown`; a pending act past its expiry becomes `expired`.
    pub fn load(root: &Path) -> Self {
        let dir = root.join(DIR);
        let mut items = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                match fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| {
                    serde_json::from_str::<Record>(&text).map_err(|e| e.to_string())
                }) {
                    Ok(record) => {
                        items.insert(record.id, record);
                    }
                    Err(error) => {
                        tracing::warn!(%error, path = %path.display(), "skipping a decision")
                    }
                }
            }
        }
        let store = Self { dir, items: Mutex::new(items), unknown: Mutex::new(Vec::new()) };
        store.migrate(&root.join(LEGACY_DIR));
        let unknown: Vec<u64> = store
            .lock()
            .values()
            .filter(|record| record.state == State::Executing)
            .map(|record| record.id)
            .collect();
        for id in unknown {
            store.change(id, |record| {
                record.state = State::Unknown;
                record.resolved_at = Some(now());
            });
            tracing::warn!(id, "a decision was running when the app went away");
            store.unknown.lock().unwrap_or_else(PoisonError::into_inner).push(id);
        }
        store
    }

    /// The records this load turned `unknown`, once.
    pub fn turned_unknown(&self) -> Vec<u64> {
        std::mem::take(&mut *self.unknown.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Notes the grant he gave with an approval.
    pub fn note_grant(&self, id: u64, grant: &str) {
        self.change(id, |record| record.grant = Some(grant.to_owned()));
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<u64, Record>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes a record through a temporary file, synced before it replaces the old one.
    fn save(&self, record: &Record) {
        let written = (|| -> io::Result<()> {
            fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(format!("{}.json", record.id));
            let temporary = path.with_extension("json.tmp");
            let bytes = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
            let mut file = fs::File::create(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        })();
        if let Err(error) = written {
            tracing::warn!(%error, id = record.id, "cannot save a decision");
        }
    }

    /// Changes record `id` and saves it. Returns the record after the change.
    fn change(&self, id: u64, edit: impl FnOnce(&mut Record)) -> Option<Record> {
        let mut items = self.lock();
        let record = items.get_mut(&id)?;
        edit(record);
        let record = record.clone();
        self.save(&record);
        Some(record)
    }

    /// Parks a new record. An act already pending for the same owner with the same call is
    /// returned instead of a second card. Numbers count up across restarts.
    pub fn park(&self, owner: &str, ask: Ask) -> Record {
        let mut items = self.lock();
        if let Ask::Action { input_sha256, .. } = &ask
            && let Some(same) = items.values().find(|record| {
                record.owner == owner
                    && record.is_open()
                    && matches!(&record.ask, Ask::Action { input_sha256: h, .. } if h == input_sha256)
            })
        {
            return same.clone();
        }
        let id = items.keys().next_back().map_or(1, |last| last + 1);
        let created = chrono::Local::now();
        let expires_at = matches!(ask, Ask::Action { .. })
            .then(|| (created + chrono::Duration::hours(EXPIRES_HOURS)).to_rfc3339());
        let record = Record {
            id,
            owner: owner.to_owned(),
            ask,
            state: State::Pending,
            created_at: created.to_rfc3339(),
            expires_at,
            resolved_at: None,
            by: None,
            answer: None,
            grant: None,
            remember: None,
            result: None,
        };
        self.save(&record);
        items.insert(id, record.clone());
        record
    }

    /// Records an act a grant covered, after it ran, so every outward act has a record.
    pub fn record_granted(
        &self,
        owner: &str,
        ask: Ask,
        grant: &str,
        ok: bool,
        output: &str,
    ) -> Record {
        let mut items = self.lock();
        let id = items.keys().next_back().map_or(1, |last| last + 1);
        let at = now();
        let record = Record {
            id,
            owner: owner.to_owned(),
            ask,
            state: if ok { State::Done } else { State::Failed },
            created_at: at.clone(),
            expires_at: None,
            resolved_at: Some(at),
            by: Some("grant".to_owned()),
            answer: None,
            grant: Some(grant.to_owned()),
            remember: None,
            result: Some(clip(output)),
        };
        self.save(&record);
        items.insert(id, record.clone());
        record
    }

    pub fn get(&self, id: u64) -> Option<Record> {
        self.lock().get(&id).cloned()
    }

    #[cfg(test)]
    pub fn all(&self) -> Vec<Record> {
        self.lock().values().cloned().collect()
    }

    /// Records still waiting for the owner, oldest first.
    pub fn open(&self) -> Vec<Record> {
        self.lock().values().filter(|record| record.is_open()).cloned().collect()
    }

    pub fn open_for(&self, owner: &str) -> Vec<Record> {
        self.lock()
            .values()
            .filter(|record| record.is_open() && record.owner == owner)
            .cloned()
            .collect()
    }

    /// Approved acts of `owner` the host has not finished running.
    pub fn in_flight_for(&self, owner: &str) -> Vec<Record> {
        self.lock()
            .values()
            .filter(|record| record.owner == owner && record.in_flight())
            .cloned()
            .collect()
    }

    /// Marks pending acts past their expiry `expired` and returns them.
    pub fn expire_due(&self) -> Vec<Record> {
        let now_at = chrono::Local::now().fixed_offset();
        let due: Vec<u64> = self
            .lock()
            .values()
            .filter(|record| {
                record.is_open()
                    && record
                        .expires_at
                        .as_deref()
                        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                        .is_some_and(|at| at <= now_at)
            })
            .map(|record| record.id)
            .collect();
        due.into_iter()
            .filter_map(|id| {
                self.change(id, |record| {
                    record.state = State::Expired;
                    record.resolved_at = Some(now());
                })
            })
            .collect()
    }

    /// Takes his answer to a pending record: refused when it is gone, answered already or
    /// expired.
    pub fn resolve(
        &self,
        id: u64,
        state: State,
        by: &str,
        edit: impl FnOnce(&mut Record),
    ) -> Result<Record, TaskError> {
        let mut items = self.lock();
        let Some(record) = items.get_mut(&id) else { return Err(TaskError::NotFound) };
        match record.state {
            State::Pending => {}
            State::Expired => {
                return Err(TaskError::Conflict(
                    "기한(72시간)이 지난 확인이에요. 필요하면 다시 부탁해 주세요.".to_owned(),
                ));
            }
            _ => return Err(TaskError::Conflict("이미 답하신 확인이에요.".to_owned())),
        }
        let expired = record
            .expires_at
            .as_deref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| at <= chrono::Local::now().fixed_offset());
        if expired {
            record.state = State::Expired;
            record.resolved_at = Some(now());
            let record = record.clone();
            self.save(&record);
            return Err(TaskError::Conflict(
                "기한(72시간)이 지난 확인이에요. 필요하면 다시 부탁해 주세요.".to_owned(),
            ));
        }
        record.state = state;
        record.by = Some(by.to_owned());
        record.resolved_at = Some(now());
        edit(record);
        let record = record.clone();
        self.save(&record);
        Ok(record)
    }

    /// The host starts running an approved act: on disk before it starts.
    pub fn executing(&self, id: u64) -> Option<Record> {
        self.change(id, |record| record.state = State::Executing)
    }

    /// The act ran (or could not run): its result.
    pub fn finish(&self, id: u64, ok: bool, output: &str) -> Option<Record> {
        self.change(id, |record| {
            record.state = if ok { State::Done } else { State::Failed };
            record.result = Some(clip(output));
            record.resolved_at = Some(now());
        })
    }

    /// Closes every pending record of `owner`: the work it belonged to ended.
    pub fn close_for(&self, owner: &str) -> Vec<Record> {
        let ids: Vec<u64> = self.open_for(owner).iter().map(|record| record.id).collect();
        ids.into_iter()
            .filter_map(|id| {
                self.change(id, |record| {
                    record.state = State::Superseded;
                    record.by = Some("closed".to_owned());
                    record.resolved_at = Some(now());
                })
            })
            .collect()
    }

    /// An act of `owner` approved for the run to make again (not one the host runs), matching
    /// the call by its hash (or, for a card of an earlier version, its words). It is marked
    /// done: the run makes the call now. Returns what he chose to remember.
    pub fn take_approved(
        &self,
        owner: &str,
        sha256: &str,
        action: &str,
    ) -> Option<Option<Remember>> {
        let mut items = self.lock();
        let record = items.values_mut().rev().find(|record| {
            record.owner == owner
                && record.state == State::Approved
                && matches!(&record.ask, Ask::Action { stored: false, input_sha256, tool, label, .. }
                    if input_sha256 == sha256 || (tool == "legacy" && label == action))
        })?;
        record.state = State::Done;
        record.result = Some("Allowed once; the work made the call again.".to_owned());
        let remember = record.remember;
        let record = record.clone();
        self.save(&record);
        Some(remember)
    }

    /// Carries the cards of earlier versions (`pending/<id>.json`) over, then sets the folder
    /// aside.
    fn migrate(&self, legacy: &Path) {
        let Ok(entries) = fs::read_dir(legacy) else { return };
        let mut carried = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(old) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<LegacyCard>(&text).ok())
            else {
                tracing::warn!(path = %path.display(), "skipping an old card");
                continue;
            };
            if self.lock().contains_key(&old.id) {
                continue;
            }
            let record = old.into_record();
            self.save(&record);
            self.lock().insert(record.id, record);
            carried += 1;
        }
        if let Err(error) = fs::rename(legacy, legacy.with_extension("migrated")) {
            tracing::warn!(%error, "cannot set the old cards aside");
        }
        tracing::info!(carried, "old cards carried over to decisions");
    }
}

/// A card as WP3 kept it in `pending/`.
#[derive(Deserialize)]
struct LegacyCard {
    id: u64,
    owner: String,
    #[serde(flatten)]
    ask: LegacyAsk,
    created_at: String,
    #[serde(default)]
    answer: Option<LegacyAnswer>,
    #[serde(default)]
    answered_at: Option<String>,
    #[serde(default)]
    used: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LegacyAsk {
    Approval {
        action: String,
        reasons: Vec<String>,
        #[serde(default)]
        offer: Option<RuleOffer>,
    },
    Question {
        question: String,
    },
    Checkpoint {
        spent_usd: f64,
        won: u64,
    },
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum LegacyAnswer {
    Approved {
        #[serde(default)]
        remember: Option<Remember>,
    },
    Denied,
    Answered {
        text: Option<String>,
    },
    Closed,
}

impl LegacyCard {
    fn into_record(self) -> Record {
        let ask = match self.ask {
            LegacyAsk::Approval { action, reasons, offer } => Ask::Action {
                tool: "legacy".to_owned(),
                input: Value::Null,
                input_sha256: call_sha256("legacy", &Value::String(action.clone())),
                effect: Effect::Unchecked,
                label: action,
                reasons,
                offer,
                stored: false,
                preconditions: Vec::new(),
            },
            LegacyAsk::Question { question } => Ask::Question { question },
            LegacyAsk::Checkpoint { spent_usd, won } => Ask::Checkpoint { spent_usd, won },
        };
        let (state, remember, answer) = match self.answer {
            None => (State::Pending, None, None),
            Some(LegacyAnswer::Approved { remember }) if self.used => (State::Done, remember, None),
            Some(LegacyAnswer::Approved { remember }) => (State::Approved, remember, None),
            Some(LegacyAnswer::Denied) => (State::Denied, None, None),
            Some(LegacyAnswer::Answered { text }) => (State::Answered, None, text),
            Some(LegacyAnswer::Closed) => (State::Superseded, None, None),
        };
        Record {
            id: self.id,
            owner: self.owner,
            ask,
            state,
            created_at: self.created_at,
            // Cards of earlier versions had no expiry; they keep none.
            expires_at: None,
            resolved_at: self.answered_at,
            by: (state != State::Pending).then(|| "card".to_owned()),
            answer,
            grant: None,
            remember,
            result: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn send(to: &str) -> Ask {
        let input = json!({"to": to, "subject": "자료", "body": "보내 드려요."});
        Ask::Action {
            tool: "mcp__mail__send_mail".to_owned(),
            input_sha256: call_sha256("mcp__mail__send_mail", &input),
            input,
            effect: Effect::Outward,
            label: "mail › send_mail".to_owned(),
            reasons: vec!["connected tool that may change things".to_owned()],
            offer: None,
            stored: true,
            preconditions: Vec::new(),
        }
    }

    #[test]
    fn records_survive_a_reload_and_a_running_act_becomes_unknown() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = DecisionStore::load(dir.path());
        let first = store.park("job-1", send("tax@example.com"));
        assert_eq!(store.park("job-1", send("tax@example.com")).id, first.id, "one card per call");
        let question = store.park("job-1", Ask::Question { question: "어느 쪽?".to_owned() });
        assert_eq!((first.label(), question.label()), ("D-1".to_owned(), "Q-2".to_owned()));
        assert!(first.expires_at.is_some() && question.expires_at.is_none());

        let store = DecisionStore::load(dir.path());
        assert_eq!(store.open().len(), 2);
        store.resolve(1, State::Approved, "card", |_| {}).expect("approve");
        assert!(store.resolve(1, State::Denied, "card", |_| {}).is_err(), "answered once");
        store.executing(1).expect("executing");
        // The app goes away here.
        let store = DecisionStore::load(dir.path());
        assert_eq!(store.get(1).map(|r| r.state), Some(State::Unknown));
        assert_eq!(store.close_for("job-1").len(), 1);
        assert!(store.open().is_empty());
        assert_eq!(store.park("desk", send("x@example.com")).id, 3);
    }

    #[test]
    fn an_expired_act_cannot_be_approved() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = DecisionStore::load(dir.path());
        let card = store.park("desk", send("a@example.com"));
        store.change(card.id, |r| r.expires_at = Some("2020-01-01T00:00:00+09:00".to_owned()));
        assert!(store.resolve(card.id, State::Approved, "card", |_| {}).is_err());
        assert_eq!(store.get(card.id).map(|r| r.state), Some(State::Expired));
        let other = store.park("desk", send("b@example.com"));
        store.change(other.id, |r| r.expires_at = Some("2020-01-01T00:00:00+09:00".to_owned()));
        assert_eq!(store.expire_due().len(), 1);
    }

    #[test]
    fn the_cards_of_wp3_are_carried_over() {
        let dir = tempfile::tempdir().expect("temp dir");
        let legacy = dir.path().join("pending");
        fs::create_dir_all(&legacy).expect("dir");
        fs::write(
            legacy.join("1.json"),
            r#"{"id":1,"owner":"job-1","kind":"approval","action":"Run: git push","reasons":["send"],"created_at":"2026-11-20T10:00:00+09:00"}"#,
        )
        .expect("card");
        fs::write(
            legacy.join("2.json"),
            r#"{"id":2,"owner":"job-1","kind":"approval","action":"Run: x","reasons":[],"created_at":"t","answer":{"state":"approved","remember":null},"answered_at":"t"}"#,
        )
        .expect("card");
        fs::write(
            legacy.join("3.json"),
            r#"{"id":3,"owner":"desk","kind":"question","question":"어느 쪽?","created_at":"t","answer":{"state":"answered","text":"왼쪽"}}"#,
        )
        .expect("card");
        let store = DecisionStore::load(dir.path());
        assert_eq!(store.get(1).map(|r| r.state), Some(State::Pending));
        assert_eq!(store.get(2).map(|r| r.state), Some(State::Approved));
        assert_eq!(store.get(3).and_then(|r| r.answer), Some("왼쪽".to_owned()));
        assert!(!legacy.exists() && dir.path().join("pending.migrated").exists());
        // An old approval goes through once when the job makes the same call again.
        assert_eq!(store.take_approved("job-1", "", "Run: x"), Some(None));
        assert_eq!(store.take_approved("job-1", "", "Run: x"), None);
        assert_eq!(DecisionStore::load(dir.path()).all().len(), 3);
    }

    #[test]
    fn a_recognisable_act_says_what_it_does() {
        let mail = json!({"to": "a@b.c", "subject": "x", "body": "y"});
        let say = |tool: &str, input: &Value| {
            headline(tool, input, Effect::Outward).map(|(sentence, _)| sentence)
        };
        assert_eq!(say("mcp__mail__send_mail", &mail).as_deref(), Some("메일을 보내려고 해요"));
        assert_eq!(
            say("mcp__gmail__reply_to_thread", &mail).as_deref(),
            Some("메일에 답장하려고 해요")
        );
        assert_eq!(
            say("mcp__slack__send_message", &json!({"channel": "c"})).as_deref(),
            Some("메시지를 보내려고 해요")
        );
        assert_eq!(
            say("mcp__calendar__create_event", &json!({})).as_deref(),
            Some("일정을 만들려고 해요")
        );
        assert_eq!(
            say("mcp__calendar__delete_event", &json!({})).as_deref(),
            Some("일정을 지우려고 해요")
        );
        assert_eq!(say("mcp__notes__frobnicate", &json!({})), None, "not recognisable");
        assert_eq!(
            say("mcp__gmail__create_draft", &mail).as_deref(),
            Some("메일 초안을 만들려고 해요")
        );
        // The screen gate's cards say what would be pressed.
        let click = json!({"action": "click (5, 6)", "target": {"name": "보내기", "control": "Button"}, "window": "새 메일"});
        assert_eq!(
            say("computer", &click).as_deref(),
            Some("화면에서 ‘보내기’ 단추를 누르려고 해요")
        );
        let enter = json!({"action": "key Return", "target": null, "window": "카카오톡"});
        assert_eq!(say("computer", &enter).as_deref(), Some("화면에서 Enter로 보내려고 해요"));
        let declared = json!({"effect": "outward", "what": "세무사님께 메일 보내기"});
        assert_eq!(say("declare", &declared).as_deref(), Some("화면에서 밖으로 보내려고 해요"));
        assert_eq!(say("computer", &json!({"action": "click"})), None, "a screen-control card");
        assert_eq!(headline("mcp__mail__send_mail", &mail, Effect::Read), None);
        assert_eq!(headline("shell", &json!({"command": "git push"}), Effect::Outward), None);
        assert_eq!(
            headline("mcp__mail__send_mail", &mail, Effect::Outward)
                .map(|(_, noun)| noun)
                .as_deref(),
            Some("메일 보내기")
        );
    }

    #[test]
    fn preconditions_name_the_files_an_act_depends_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("보고서.pdf"), "pdf").expect("file");
        let found = preconditions(
            dir.path(),
            "mcp__mail__send_mail",
            &json!({"to": "a@b.c", "attachments": ["보고서.pdf", "없음.pdf"]}),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(changed_precondition(&found), None);
        fs::write(dir.path().join("보고서.pdf"), "changed pdf").expect("edit");
        assert!(changed_precondition(&found).is_some());
        let shell = preconditions(dir.path(), "shell", &json!({"command": "scp 보고서.pdf host:"}));
        assert_eq!(shell.len(), 1);
    }
}
