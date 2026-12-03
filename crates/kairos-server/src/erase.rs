//! Erasing conversation history at the owner's word: some messages, a period, whole jobs, or
//! everything. He does it himself on the screens (each with a confirm step), or asks the desk,
//! whose `erase_history` call waits for his yes on a card and is run by the host exactly as
//! approved.
//!
//! What goes is moved aside to `erased/<id>/` (the thread's entries, the job folders, their undo
//! records and his attached files) for a day, so the 되돌리기 right after and the list in the
//! settings can bring it back; after that it is gone for good. The desk's own sessions hold the
//! conversation too, so they are removed and the desk opens a fresh one. Running jobs and cards
//! still waiting for him stay. Memory, skills, the journal, promises, the spending ledger and the
//! decision records are not touched.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use kairos_core::{agent::ApprovedRun, journal};
use kairos_tools::undo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    attachments::ATTACHMENTS_DIR,
    events::{TaskError, TaskEvent},
    jobs::TaskManager,
    store::{self, TaskEntry},
    task_error,
    thread::{self, Speaker, ThreadEntry},
};

pub const DIR: &str = "erased";
/// How long an erase can be brought back.
pub const KEEP_HOURS: i64 = 24;
const MANIFEST: &str = "manifest.json";
const ENTRIES: &str = "thread.jsonl";
const WORKSPACES: &str = "workspaces";
const UNDO: &str = "undo";
const NEXT_FILE: &str = "next";
/// How long an approved erase waits for the desk to finish what it is saying.
const DESK_WAIT: Duration = Duration::from_secs(60);

/// One erase, restore or purge at a time.
static BUSY: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    BUSY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What to erase.
#[derive(Debug, Clone, Default)]
pub(crate) struct Selection {
    /// Thread entries: his message, or any entry of a desk turn (the whole turn goes), or an
    /// entry of a job (the job goes).
    pub messages: Vec<u64>,
    /// Jobs that ended, with their records.
    pub jobs: Vec<String>,
    /// Entries from this one on (`last`).
    pub from_seq: Option<u64>,
    /// Entries said on these local days, both included, and the jobs that started then.
    pub days: Option<(NaiveDate, NaiveDate)>,
    /// The whole thread and every job that ended.
    pub all: bool,
    /// Entries from this one on stay: what came after the request (an approved card's own
    /// entries and what followed them).
    pub until_seq: Option<u64>,
    /// The card that asked for this erase.
    pub card: Option<u64>,
}

/// What a selection comes to, now.
#[derive(Debug, Default)]
struct Plan {
    seqs: BTreeSet<u64>,
    /// Ended jobs whose records go: id and title.
    jobs: Vec<(String, String)>,
    /// Stored names of his attached files that nothing kept refers to.
    files: Vec<String>,
    /// Messages in words among `seqs`, outside the jobs.
    said: usize,
    /// The first of them in words (his, when he said one), so he knows which they are.
    first: Option<String>,
    all: bool,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.seqs.is_empty() && self.jobs.is_empty()
    }

    /// What goes, in his words, for a card and the settings.
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        let first = self.first.as_deref().filter(|_| !self.all).map(|text| clip(text, 24));
        if let (Some(first), 1) = (&first, self.said) {
            parts.push(format!("메시지 ‘{first}’"));
        } else if let Some(first) = &first {
            parts.push(format!("‘{first}’ 등 메시지 {}개", self.said));
        } else if self.said > 0 {
            parts.push(format!("메시지 {}개", self.said));
        } else if self.jobs.is_empty() {
            parts.push(format!("기록 {}개", self.seqs.len()));
        }
        match self.jobs.as_slice() {
            [] => {}
            [(_, title)] => parts.push(format!("끝난 일 ‘{}’", clip(title, 30))),
            [(_, title), rest @ ..] => {
                parts.push(format!("끝난 일 ‘{}’ 외 {}개", clip(title, 30), rest.len()))
            }
        }
        let what = parts.join("와 ");
        if self.all { format!("대화 기록 전부({what})") } else { what }
    }

    /// The same in English, for the model.
    fn english(&self) -> String {
        let mut text = format!("{} message(s)", self.said);
        if !self.jobs.is_empty() {
            text.push_str(&format!(" and {} ended job(s)", self.jobs.len()));
        }
        if self.all { format!("the whole conversation history: {text}") } else { text }
    }
}

/// One erase, as it is kept aside.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    id: String,
    /// RFC 3339.
    at: String,
    /// `owner`, or `kairos` (approved on a card).
    by: String,
    summary: String,
    said: usize,
    jobs: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    all: bool,
    #[serde(default)]
    card: Option<u64>,
}

/// An erase that can still be brought back.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ErasedView {
    pub id: String,
    pub at: String,
    /// `owner` or `kairos`.
    pub by: String,
    /// What went, in Korean.
    pub summary: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub messages: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub jobs: usize,
    pub all: bool,
    /// When it is gone for good (RFC 3339).
    pub until: String,
}

/// What `POST /api/history/erase` takes: messages, jobs, or everything.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Default, Deserialize)]
pub struct EraseBody {
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number[]"))]
    pub messages: Vec<u64>,
    #[serde(default)]
    pub jobs: Vec<String>,
    #[serde(default)]
    pub all: bool,
}

fn clip(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let mut out: String = line.chars().take(max).collect();
    out.push('…');
    out
}

/// The decision card an entry draws, if it draws one.
fn card_of(event: &TaskEvent) -> Option<u64> {
    match event {
        TaskEvent::ApprovalRequested { id, .. }
        | TaskEvent::ApprovalResolved { id, .. }
        | TaskEvent::Decision { id, .. }
        | TaskEvent::QuestionAsked { id, .. }
        | TaskEvent::QuestionAnswered { id, .. } => Some(*id),
        _ => None,
    }
}

/// The desk's turns: its entries, each run closed by its `finished` line.
fn desk_turns(entries: &[ThreadEntry]) -> Vec<Vec<u64>> {
    let mut turns = Vec::new();
    let mut turn = Vec::new();
    // A job's lines go with the job, not with the turn that handed it over.
    for entry in entries.iter().filter(|entry| entry.from == Speaker::Desk && entry.job.is_none()) {
        turn.push(entry.seq);
        if matches!(entry.event, TaskEvent::Finished { .. }) {
            turns.push(std::mem::take(&mut turn));
        }
    }
    if !turn.is_empty() {
        turns.push(turn);
    }
    turns
}

fn local_day(entry: &ThreadEntry, zone: &chrono_tz::Tz) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(&entry.at)
        .ok()
        .map(|at| at.with_timezone(zone).date_naive())
}

impl TaskManager {
    /// What `selection` comes to now. Refuses work still going and cards still waiting.
    fn erase_plan(&self, selection: &Selection) -> Result<Plan, TaskError> {
        let entries = self.thread().all();
        let zone = self.toolbox().clock.zone();
        let decisions = self.decisions();
        let mut kept_cards: HashSet<u64> = decisions.open().iter().map(|card| card.id).collect();
        kept_cards.extend(selection.card);
        let jobs: HashMap<String, (String, bool)> = self
            .list()
            .into_iter()
            .map(|job| (job.id, (job.title, job.status.is_active())))
            .collect();
        let active = |id: &str| jobs.get(id).is_some_and(|(_, active)| *active);
        let protected = |entry: &ThreadEntry| {
            entry.job.as_deref().is_some_and(active)
                || card_of(&entry.event).is_some_and(|id| {
                    kept_cards.contains(&id) || decisions.get(id).is_some_and(|c| c.in_flight())
                })
        };
        let before_cut = |seq: u64| selection.until_seq.is_none_or(|until| seq < until);

        let mut erased_jobs: BTreeSet<String> = BTreeSet::new();
        let mut seqs: BTreeSet<u64> = BTreeSet::new();
        let mut started: HashMap<&str, &ThreadEntry> = HashMap::new();
        for entry in &entries {
            if let Some(job) = entry.job.as_deref() {
                started.entry(job).or_insert(entry);
            }
        }
        for id in &selection.jobs {
            if active(id) {
                return Err(TaskError::Conflict(STILL_RUNNING.to_owned()));
            }
            if !jobs.contains_key(id) && !started.contains_key(id.as_str()) {
                return Err(TaskError::NotFound);
            }
            erased_jobs.insert(id.clone());
        }
        let turns = desk_turns(&entries);
        let turn_at: HashMap<u64, usize> = turns
            .iter()
            .enumerate()
            .flat_map(|(index, turn)| turn.iter().map(move |seq| (*seq, index)))
            .collect();
        let turn_of = |seq: u64| turn_at.get(&seq).map(|index| turns[*index].as_slice());
        for seq in &selection.messages {
            let entry = entries
                .iter()
                .find(|entry| entry.seq == *seq)
                .ok_or_else(|| TaskError::BadRequest("그 메시지는 이미 없어요.".to_owned()))?;
            if protected(entry) {
                return Err(TaskError::Conflict(STILL_WAITING.to_owned()));
            }
            match (&entry.from, entry.job.as_deref()) {
                (Speaker::Job, Some(job)) => {
                    erased_jobs.insert(job.to_owned());
                }
                (Speaker::Desk, _) => seqs.extend(turn_of(*seq).into_iter().flatten()),
                _ => {
                    seqs.insert(*seq);
                }
            }
        }

        // A span: the whole thread, a stretch from one entry on, or some days.
        let in_span = |entry: &ThreadEntry| {
            selection.all
                || selection.from_seq.is_some_and(|from| entry.seq >= from)
                || selection.days.is_some_and(|(first, last)| {
                    local_day(entry, &zone).is_some_and(|day| day >= first && day <= last)
                })
        };
        if selection.all || selection.from_seq.is_some() || selection.days.is_some() {
            // Jobs go with the span they started in; one with no line in the thread (an old
            // conversation) only with everything.
            let known: BTreeSet<&str> =
                jobs.keys().map(String::as_str).chain(started.keys().copied()).collect();
            for id in known {
                let starts_in = match started.get(id) {
                    Some(first) => in_span(first) && before_cut(first.seq),
                    None => selection.all,
                };
                if starts_in && !active(id) {
                    erased_jobs.insert(id.to_owned());
                }
            }
            for entry in entries.iter().filter(|entry| entry.job.is_none() && in_span(entry)) {
                match entry.from {
                    Speaker::Desk => seqs.extend(turn_of(entry.seq).into_iter().flatten()),
                    _ => {
                        seqs.insert(entry.seq);
                    }
                }
            }
        }
        for entry in &entries {
            if entry.job.as_ref().is_some_and(|job| erased_jobs.contains(job)) {
                seqs.insert(entry.seq);
            }
        }
        let by_seq: HashMap<u64, &ThreadEntry> = entries.iter().map(|e| (e.seq, e)).collect();
        seqs.retain(|seq| before_cut(*seq) && by_seq.get(seq).is_some_and(|e| !protected(e)));

        // His files go with the last message that carries them.
        let files_of = |entry: &ThreadEntry| -> Vec<String> {
            match &entry.event {
                TaskEvent::UserMessage { attachments, .. } => {
                    attachments.iter().map(|file| file.name.clone()).collect()
                }
                _ => Vec::new(),
            }
        };
        let kept_files: HashSet<String> =
            entries.iter().filter(|entry| !seqs.contains(&entry.seq)).flat_map(files_of).collect();
        let mut files: BTreeSet<String> = entries
            .iter()
            .filter(|entry| seqs.contains(&entry.seq))
            .flat_map(files_of)
            .filter(|name| !kept_files.contains(name))
            .collect();
        if selection.all
            && let Ok(dir) = fs::read_dir(self.thread().dir().join(ATTACHMENTS_DIR))
        {
            files.extend(
                dir.flatten()
                    .filter(|file| file.path().is_file())
                    .map(|file| file.file_name().to_string_lossy().into_owned())
                    .filter(|name| !kept_files.contains(name)),
            );
        }
        let words: Vec<&ThreadEntry> = seqs
            .iter()
            .filter_map(|seq| by_seq.get(seq).copied())
            .filter(|entry| entry.job.is_none() && thread::is_said(entry))
            .collect();
        let first =
            words.iter().find(|entry| entry.from == Speaker::Owner).or(words.first()).and_then(
                |entry| match &entry.event {
                    TaskEvent::UserMessage { text, .. } | TaskEvent::Text { text } => {
                        Some(text.clone()).filter(|text| !text.trim().is_empty())
                    }
                    _ => None,
                },
            );
        let said = words.len();
        let jobs = erased_jobs
            .into_iter()
            .map(|id| {
                let title = jobs.get(&id).map(|(title, _)| title.clone()).unwrap_or_default();
                (id, title)
            })
            .collect();
        Ok(Plan { seqs, jobs, files: files.into_iter().collect(), said, first, all: selection.all })
    }

    /// Erases `selection` now: moves it aside, tells every screen, and has the desk start a
    /// fresh session. `by`: `owner` or `kairos`.
    pub(crate) fn erase(&self, selection: &Selection, by: &str) -> Result<ErasedView, TaskError> {
        if self.desk().busy() {
            return Err(TaskError::Conflict(
                "Kairos가 답하는 중이에요. 답이 끝난 뒤에 지워 주세요.".to_owned(),
            ));
        }
        let _one = one_at_a_time();
        let plan = self.erase_plan(selection)?;
        if plan.is_empty() {
            return Err(TaskError::BadRequest("지울 대화가 없어요.".to_owned()));
        }
        self.sweep_erased();
        let root = self.erased_dir();
        let id = next_id(&root).map_err(io_failure)?;
        let batch = root.join(&id);
        fs::create_dir_all(&batch).map_err(io_failure)?;

        // Kept aside before anything is taken out.
        let mut lines = String::new();
        for entry in self.thread().all().iter().filter(|entry| plan.seqs.contains(&entry.seq)) {
            let line = serde_json::to_string(entry).map_err(std::io::Error::other);
            lines.push_str(&line.map_err(io_failure)?);
            lines.push('\n');
        }
        fs::write(batch.join(ENTRIES), lines).map_err(io_failure)?;
        let removed = self.thread().remove(&plan.seqs).map_err(io_failure)?;

        let mut gone_jobs = Vec::new();
        for (job, _) in &plan.jobs {
            let entry = {
                let mut tasks = self.tasks();
                let Some(at) = tasks.iter().position(|entry| entry.lock().summary.id == *job)
                else {
                    continue;
                };
                tasks.remove(at)
            };
            move_into(&entry.dir, &batch.join(WORKSPACES));
            move_into(&undo::path_for(&self.dirs().root, job), &batch.join(UNDO));
            gone_jobs.push(job.clone());
        }
        let attachments = self.thread().dir().join(ATTACHMENTS_DIR);
        for name in &plan.files {
            move_into(&attachments.join(name), &batch.join(ATTACHMENTS_DIR));
        }

        let summary = plan.summary();
        let manifest = Manifest {
            id: id.clone(),
            at: self.toolbox().clock.now().to_rfc3339(),
            by: by.to_owned(),
            summary: summary.clone(),
            said: plan.said,
            jobs: gone_jobs,
            files: plan.files.clone(),
            all: plan.all,
            card: selection.card,
        };
        store::write_atomic(&batch.join(MANIFEST), &manifest).map_err(io_failure)?;

        let mut note = journal::Entry::new(&manifest.at, "erased", &plan.english());
        note.id = Some(id.clone());
        note.status = Some(by.to_owned());
        self.journal(&note);
        self.desk().reset_soon();
        self.state_changed();
        tracing::info!(%id, entries = removed.len(), jobs = plan.jobs.len(), "history erased");
        Ok(view_of(&manifest))
    }

    /// Erases whatever an approved `erase_history` card stored, once. Waits a while for the
    /// desk to finish what it is saying.
    pub(crate) async fn run_erase_card(&self, card: u64, input: &Value) -> ApprovedRun {
        let done = |ok: bool, output: String| ApprovedRun { ok, output, tampers: Vec::new() };
        let mut selection = match selection_of(input) {
            Ok(selection) => selection,
            Err(error) => return done(false, format!("Not erased: {error}")),
        };
        selection.until_seq = input.get("until_seq").and_then(Value::as_u64);
        selection.from_seq = input.get("from_seq").and_then(Value::as_u64);
        selection.card = Some(card);
        let waited = tokio::time::Instant::now();
        while self.desk().busy() && waited.elapsed() < DESK_WAIT {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        match self.erase(&selection, "kairos") {
            Ok(view) => done(
                true,
                format!(
                    "Erased {} (erase {}). The desk starts a fresh session; what was erased is not \
                     in it. He can bring it back for {KEEP_HOURS} hours from the settings \
                     (지난 기록 › 지운 대화). Memory, skills, the journal and promises were not touched.",
                    view.summary, view.id
                ),
            ),
            Err(error) => done(false, format!("Not erased: {}", crate::jobs::error_text(&error))),
        }
    }

    /// The desk's `erase_history` call, resolved for its card: what would go now, and the call
    /// as stored, with the summary he reads and the point after which nothing goes.
    pub(crate) fn erase_plan_for_card(&self, input: &Value) -> Result<(String, Value), String> {
        let mut selection = selection_of(input)?;
        let until = self.thread().next_seq();
        selection.until_seq = Some(until);
        if input.get("scope").and_then(Value::as_str) == Some("last") {
            let count = input.get("count").and_then(Value::as_u64).unwrap_or(1).clamp(1, 1000);
            selection.from_seq = Some(self.erase_from(count as usize));
        }
        let plan = self.erase_plan(&selection).map_err(|error| crate::jobs::error_text(&error))?;
        if plan.is_empty() {
            return Err("Nothing to erase: no conversation matches.".to_owned());
        }
        let mut stored = input.clone();
        if let Some(object) = stored.as_object_mut() {
            object.insert("summary".to_owned(), json!(plan.summary()));
            object.insert("until_seq".to_owned(), json!(until));
            if let Some(from) = selection.from_seq {
                object.insert("from_seq".to_owned(), json!(from));
            }
        }
        Ok((format!("Erase {}", plan.english()), stored))
    }

    /// Where `last` starts: his `count` messages before the one this wake answers.
    fn erase_from(&self, count: usize) -> u64 {
        let current = self.thread().last_owner_seq();
        let mut his: Vec<u64> = self
            .thread()
            .all()
            .iter()
            .filter(|entry| {
                entry.from == Speaker::Owner
                    && matches!(entry.event, TaskEvent::UserMessage { .. })
                    && Some(entry.seq) != current
            })
            .map(|entry| entry.seq)
            .collect();
        let skip = his.len().saturating_sub(count);
        his.drain(..skip);
        his.first().copied().or(current).unwrap_or(u64::MAX)
    }

    fn erased_dir(&self) -> PathBuf {
        self.dirs().root.join(DIR)
    }

    /// The erases that can still be brought back, newest first.
    pub(crate) fn erased(&self) -> Vec<ErasedView> {
        self.sweep_erased();
        let mut views: Vec<(u64, ErasedView)> = manifests(&self.erased_dir())
            .into_iter()
            .map(|(_, manifest)| (number(&manifest.id), view_of(&manifest)))
            .collect();
        views.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
        views.into_iter().map(|(_, view)| view).collect()
    }

    /// Brings an erase back: the thread's entries under their own numbers, the jobs with
    /// their records, his files. The desk's sessions do not come back.
    pub(crate) fn restore_erased(&self, id: &str) -> Result<ErasedView, TaskError> {
        let _one = one_at_a_time();
        let batch = self.batch(id)?;
        let manifest = read_manifest(&batch).ok_or(TaskError::NotFound)?;
        let entries: Vec<ThreadEntry> = fs::read_to_string(batch.join(ENTRIES))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        self.thread().restore(entries).map_err(io_failure)?;
        for folder in children(&batch.join(WORKSPACES)) {
            let Some(name) = folder.file_name() else { continue };
            let target = self.dirs().workspaces.join(name);
            if target.exists() || fs::rename(&folder, &target).is_err() {
                tracing::warn!(folder = %folder.display(), "cannot bring a job folder back");
                continue;
            }
            if let Some(loaded) = store::load_one(&target) {
                let entry = TaskEntry::new(
                    loaded.snapshot,
                    loaded.job,
                    loaded.dir,
                    Arc::clone(self.activity()),
                );
                let mut tasks = self.tasks();
                tasks.push(entry);
                tasks.sort_by(|a, b| a.lock().summary.created_at.cmp(&b.lock().summary.created_at));
            }
        }
        let undo_dir = self.dirs().root.join(undo::DIR);
        for file in children(&batch.join(UNDO)) {
            move_into(&file, &undo_dir);
        }
        let attachments = self.thread().dir().join(ATTACHMENTS_DIR);
        for file in children(&batch.join(ATTACHMENTS_DIR)) {
            move_into(&file, &attachments);
        }
        if let Err(error) = fs::remove_dir_all(&batch) {
            tracing::warn!(%error, "cannot remove the restored erase");
        }
        let mut note = journal::Entry::new(
            &self.toolbox().clock.now().to_rfc3339(),
            "erased",
            "brought an erase back",
        );
        note.id = Some(manifest.id.clone());
        note.status = Some("restored".to_owned());
        self.journal(&note);
        self.state_changed();
        Ok(view_of(&manifest))
    }

    /// Deletes an erase for good, before its day is up.
    pub(crate) fn purge_erased(&self, id: &str) -> Result<(), TaskError> {
        let _one = one_at_a_time();
        let batch = self.batch(id)?;
        fs::remove_dir_all(&batch).map_err(io_failure)
    }

    fn batch(&self, id: &str) -> Result<PathBuf, TaskError> {
        // Only names this module makes.
        let digits = id.strip_prefix('E').unwrap_or("");
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(TaskError::NotFound);
        }
        let batch = self.erased_dir().join(id);
        if batch.join(MANIFEST).is_file() { Ok(batch) } else { Err(TaskError::NotFound) }
    }

    /// Deletes for good what was erased more than a day ago.
    pub(crate) fn sweep_erased(&self) {
        let now = self.toolbox().clock.now();
        for (dir, manifest) in manifests(&self.erased_dir()) {
            let due = chrono::DateTime::parse_from_rfc3339(&manifest.at)
                .map(|at| at + chrono::Duration::hours(KEEP_HOURS) <= now)
                .unwrap_or(true);
            if due && let Err(error) = fs::remove_dir_all(&dir) {
                tracing::warn!(%error, "cannot delete an old erase");
            }
        }
    }
}

const STILL_RUNNING: &str = "아직 하고 있는 일은 지울 수 없어요. 먼저 멈춰 주세요.";
const STILL_WAITING: &str = "답을 기다리는 확인이나 아직 하고 있는 일의 메시지는 지울 수 없어요.";

/// A selection from the model's call (`scope` and its fields).
fn selection_of(input: &Value) -> Result<Selection, String> {
    let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::trim);
    let day = |key: &str| -> Result<Option<NaiveDate>, String> {
        text(key)
            .filter(|value| !value.is_empty())
            .map(|value| {
                NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .map_err(|_| format!("`{key}` must be a date like 2026-12-01."))
            })
            .transpose()
    };
    match text("scope") {
        Some("all") => Ok(Selection { all: true, ..Selection::default() }),
        Some("last") => Ok(Selection::default()),
        Some("period") => {
            let first = day("from")?.ok_or("`period` needs `from`.")?;
            let last = day("until")?.unwrap_or(first);
            if last < first {
                return Err("`until` is before `from`.".to_owned());
            }
            Ok(Selection { days: Some((first, last)), ..Selection::default() })
        }
        Some("job") => {
            let job = text("job").filter(|id| !id.is_empty()).ok_or("`job` needs the job's id.")?;
            Ok(Selection { jobs: vec![job.to_owned()], ..Selection::default() })
        }
        _ => Err("`scope` must be last, period, job or all.".to_owned()),
    }
}

fn io_failure(error: std::io::Error) -> TaskError {
    tracing::warn!(%error, "erase failed");
    TaskError::Unavailable("대화 기록을 옮기지 못했어요. 잠시 뒤에 다시 해 주세요.".to_owned())
}

/// Moves a file or folder into `dir`, keeping its name; nothing when it is not there.
fn move_into(path: &Path, dir: &Path) {
    let Some(name) = path.file_name() else { return };
    if !path.exists() {
        return;
    }
    let moved = fs::create_dir_all(dir).and_then(|()| fs::rename(path, dir.join(name)));
    if let Err(error) = moved {
        tracing::warn!(%error, path = %path.display(), "cannot move an erased file");
    }
}

fn children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|items| items.flatten().map(|item| item.path()).collect())
        .unwrap_or_default()
}

fn number(id: &str) -> u64 {
    id.trim_start_matches('E').parse().unwrap_or(0)
}

/// The next erase's id, `E1`, `E2`, …, counted in a file so a number is never used twice.
fn next_id(root: &Path) -> std::io::Result<String> {
    fs::create_dir_all(root)?;
    let path = root.join(NEXT_FILE);
    let next: u64 = fs::read_to_string(&path).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(1);
    fs::write(&path, (next + 1).to_string())?;
    Ok(format!("E{next}"))
}

fn read_manifest(batch: &Path) -> Option<Manifest> {
    serde_json::from_str(&fs::read_to_string(batch.join(MANIFEST)).ok()?).ok()
}

fn manifests(root: &Path) -> Vec<(PathBuf, Manifest)> {
    children(root)
        .into_iter()
        .filter(|dir| dir.is_dir())
        .filter_map(|dir| read_manifest(&dir).map(|manifest| (dir, manifest)))
        .collect()
}

fn view_of(manifest: &Manifest) -> ErasedView {
    let until = chrono::DateTime::parse_from_rfc3339(&manifest.at)
        .map(|at| (at + chrono::Duration::hours(KEEP_HOURS)).to_rfc3339())
        .unwrap_or_default();
    ErasedView {
        id: manifest.id.clone(),
        at: manifest.at.clone(),
        by: manifest.by.clone(),
        summary: manifest.summary.clone(),
        messages: manifest.said,
        jobs: manifest.jobs.len(),
        all: manifest.all,
        until,
    }
}

// ----- the API ------------------------------------------------------------------------------

/// His erase, from the screens: messages, jobs, or everything.
pub(crate) async fn erase(State(state): State<AppState>, Json(body): Json<EraseBody>) -> Response {
    let erased = tokio::task::spawn_blocking(move || {
        let manager = state.tasks();
        let selection = Selection {
            messages: body.messages,
            jobs: body.jobs,
            all: body.all,
            until_seq: body.all.then(|| manager.thread().next_seq()),
            ..Selection::default()
        };
        if selection.messages.is_empty() && selection.jobs.is_empty() && !selection.all {
            return Err(TaskError::BadRequest("무엇을 지울지 골라 주세요.".to_owned()));
        }
        manager.erase(&selection, "owner")
    })
    .await;
    match erased {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err(failure)) => task_error(failure),
        Err(_) => task_error(TaskError::Unavailable("대화 기록을 지우지 못했어요.".to_owned())),
    }
}

pub(crate) async fn list(State(state): State<AppState>) -> Json<Vec<ErasedView>> {
    Json(state.tasks().erased())
}

pub(crate) async fn restore(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let restored = tokio::task::spawn_blocking(move || state.tasks().restore_erased(&id)).await;
    match restored {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err(TaskError::NotFound)) => task_error(TaskError::BadRequest(
            "되살릴 수 있는 기간이 지났거나 이미 되살렸어요.".to_owned(),
        )),
        Ok(Err(failure)) => task_error(failure),
        Err(_) => task_error(TaskError::Unavailable("되살리지 못했어요.".to_owned())),
    }
}

pub(crate) async fn purge(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match tokio::task::spawn_blocking(move || state.tasks().purge_erased(&id)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(failure)) => task_error(failure),
        Err(_) => task_error(TaskError::Unavailable("지우지 못했어요.".to_owned())),
    }
}
