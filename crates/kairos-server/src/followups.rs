//! Promises on the server: the pass that brings them due, the probes it runs without the model,
//! and the API behind 오늘's 약속.
//!
//! A promise whose time came is recorded as handled before anything acts on it, drawn into the
//! thread with the time it was set for, and wakes the desk. In quiet hours it waits for them to
//! end. A probe runs every few minutes; its first run only records what is there, and only a
//! new or changed match wakes the desk (a file that went away does not, so moving a file out of
//! a watched folder never wakes it again). Nothing here calls the model.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration as StdDuration, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use kairos_core::{
    notify::QuietHours,
    proactive::{
        Origin, StoreError,
        followups::{self, FollowUp, FollowUpStore, Patch, Probe, State as Kept},
        schedule::{Due, Rule},
    },
    security::{self, LogEntry},
};
use kairos_tools::trust;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    AppState, error, events::TaskEvent, jobs::TaskManager, thread::Speaker, wake::WakeKind,
};

/// Most matching files a probe remembers.
const PROBE_MAX_KEEP: usize = 300;
/// Most folder entries a probe looks at.
const PROBE_MAX_SCAN: usize = 5000;
/// How deep a recursive probe goes.
const PROBE_MAX_DEPTH: usize = 3;
/// How long a probe's connected tool gets.
const PROBE_CALL_LIMIT: StdDuration = StdDuration::from_secs(60);
/// Names a probe skips: downloads in progress, Office lock files, hidden files.
const PARTIAL_SUFFIXES: &[&str] = &[".crdownload", ".part", ".partial", ".tmp", ".download"];

/// How a rule repeats, in Korean.
pub(crate) fn rule_words(rule: &Rule) -> Option<String> {
    Some(match rule {
        Rule::Once { .. } => return None,
        Rule::Daily { time } => format!("매일 {time}"),
        Rule::Weekly { days, time } => {
            let names = ["월", "화", "수", "목", "금", "토", "일"];
            let list: Vec<&str> = days
                .iter()
                .filter_map(|d| names.get(usize::from(*d).wrapping_sub(1)).copied())
                .collect();
            format!("매주 {} {time}", list.join("·"))
        }
        Rule::Interval { minutes, .. } if minutes % 60 == 0 => format!("{}시간마다", minutes / 60),
        Rule::Interval { minutes, .. } => format!("{minutes}분마다"),
    })
}

/// What a probe watches, in Korean.
pub(crate) fn watch_words(probe: &Probe) -> String {
    match probe {
        Probe::Files { folder, pattern, recursive } => {
            let name = Path::new(folder)
                .file_name()
                .map_or_else(|| folder.clone(), |n| n.to_string_lossy().into_owned());
            format!("{name}{}의 ‘{pattern}’ 파일", if *recursive { "(하위 폴더 포함)" } else { "" })
        }
        Probe::Connector { tool, .. } => {
            let label = tool.strip_prefix("mcp__").unwrap_or(tool).replacen("__", "의 ", 1);
            format!("{label} 결과")
        }
    }
}

/// A local `YYYY-MM-DDTHH:MM` in `tz`.
pub(crate) fn local_moment(text: &str, tz: &Tz) -> Option<DateTime<Utc>> {
    let naive = NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%dT%H:%M").ok()?;
    tz.from_local_datetime(&naive).earliest().map(|t| t.with_timezone(&Utc))
}

fn rfc3339_in(at: DateTime<Utc>, tz: &Tz) -> String {
    at.with_timezone(tz).to_rfc3339()
}

/// The thread's entry for a promise.
pub(crate) fn promise_event(item: &FollowUp, action: &str) -> TaskEvent {
    let tz = item.zone();
    TaskEvent::Promise {
        id: item.id,
        action: action.to_owned(),
        what: item.what.clone(),
        next: item.next_due().map(|t| rfc3339_in(t, &tz)),
        every: item.rule.as_ref().and_then(rule_words),
        watch: item.probe.as_ref().map(watch_words),
        at: None,
        missed: false,
        change: None,
    }
}

/// What a files probe saw: one line per match (`name\tsize\tmtime`), sorted.
fn list_files(folder: &Path, pattern: &str, recursive: bool) -> Result<Vec<String>, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not there", folder.display()));
    }
    let mut lines = Vec::new();
    let mut scanned = 0;
    let mut stack = vec![(folder.to_path_buf(), 0)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                return Err(format!("cannot read {}: {error}", dir.display()));
            }
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            scanned += 1;
            if scanned > PROBE_MAX_SCAN {
                break 'walk;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if recursive && depth < PROBE_MAX_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            let lower = name.to_lowercase();
            if name.starts_with('.')
                || name.starts_with("~$")
                || PARTIAL_SUFFIXES.iter().any(|s| lower.ends_with(s))
                || !followups::name_matches(pattern, &name)
            {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(folder)
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or(name);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            lines.push(format!("{relative}\t{}\t{mtime}", meta.len()));
        }
    }
    lines.sort();
    lines.truncate(PROBE_MAX_KEEP);
    Ok(lines)
}

/// What changed between two files listings: new and changed names (removals do not count).
fn file_changes(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let parse = |text: &str| -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(name, rest)| (name.to_owned(), rest.to_owned()))
            .collect()
    };
    let (old, new) = (parse(before), parse(after));
    let mut added = Vec::new();
    let mut changed = Vec::new();
    for (name, rest) in &new {
        match old.get(name) {
            None => added.push(name.clone()),
            Some(was) if was != rest => changed.push(name.clone()),
            Some(_) => {}
        }
    }
    (added, changed)
}

fn names(list: &[String], max: usize) -> String {
    let shown: Vec<&str> = list.iter().take(max).map(String::as_str).collect();
    let more = list.len().saturating_sub(max);
    if more > 0 { format!("{} 외 {more}개", shown.join(", ")) } else { shown.join(", ") }
}

/// What a probe run found: the fingerprint it keeps, and how to say a change against the one
/// before (Korean for the thread, English for the desk), or `None` when nothing counts.
struct Seen {
    fingerprint: String,
    kind: SeenKind,
}

enum SeenKind {
    Files,
    Result { tool: String },
}

impl Seen {
    fn change_from(&self, before: &str) -> Option<(String, String)> {
        if before == self.fingerprint {
            return None;
        }
        match &self.kind {
            SeenKind::Files => {
                let (added, changed) = file_changes(before, &self.fingerprint);
                if added.is_empty() && changed.is_empty() {
                    return None;
                }
                let mut korean = Vec::new();
                let mut english = Vec::new();
                if !added.is_empty() {
                    korean.push(format!("새 파일: {}", names(&added, 5)));
                    english.push(format!("new: {}", added.join(", ")));
                }
                if !changed.is_empty() {
                    korean.push(format!("바뀐 파일: {}", names(&changed, 5)));
                    english.push(format!("changed: {}", changed.join(", ")));
                }
                Some((korean.join(" · "), english.join("; ")))
            }
            SeenKind::Result { tool } => Some((
                "결과 달라짐".to_owned(),
                format!("the result of {tool} changed; call it to see what is new"),
            )),
        }
    }
}

impl TaskManager {
    pub(crate) fn followups(&self) -> FollowUpStore {
        FollowUpStore::new(&self.dirs().root)
    }

    /// Whether `now` falls in the owner's quiet hours.
    pub(crate) fn quiet_at(&self, now: DateTime<Utc>) -> bool {
        let settings = self.activity().settings();
        let local = now.with_timezone(&self.toolbox().clock.zone()).time();
        QuietHours::parse(&settings.quiet_hours).ok().flatten().is_some_and(|q| q.contains(local))
    }

    /// One pass over the promises at `now`: those whose time came wake the desk (or wait out
    /// quiet hours), probes that are due run, and a probe that saw something new wakes it.
    pub async fn followup_tick(&self, now: DateTime<Utc>) {
        let _one_at_a_time = self.scheduler_lock().lock().await;
        self.expire_due();
        self.sweep_erased();
        self.lapse_extension_drafts(now);
        if !self.followups_trusted() {
            self.review_tick(now);
            return;
        }
        let quiet = self.quiet_at(now);
        let store = self.followups();
        for item in store.active() {
            match item.due(now) {
                Due::Fire { at, missed } => {
                    if quiet {
                        if !item.held && store.set_held(item.id, true).is_ok() {
                            self.state_changed();
                        }
                        continue;
                    }
                    self.fire(&store, &item, at, missed, now);
                    continue;
                }
                Due::Skip { at } => {
                    let _ = store.skip(item.id, at);
                }
                Due::Idle | Due::Retry => {}
            }
            if item.expired(now) {
                if store.finish(item.id, now).is_ok()
                    && let Some(done) = store.get(item.id)
                {
                    self.thread().append(Speaker::Host, None, promise_event(&done, "kept"));
                    self.journal_promise(&done, "kept");
                    self.state_changed();
                }
                continue;
            }
            if !quiet && item.probe_due(now) {
                self.run_probe(&store, &item, now).await;
            }
        }
        self.review_tick(now);
    }

    /// A promise's time came: recorded as handled first, then drawn with the time it was set
    /// for, then the desk is woken.
    fn fire(
        &self,
        store: &FollowUpStore,
        item: &FollowUp,
        at: DateTime<Utc>,
        missed: bool,
        now: DateTime<Utc>,
    ) {
        if store.fired(item.id, at, now).is_err() {
            return;
        }
        let tz = item.zone();
        let mut event = promise_event(item, "due");
        if let TaskEvent::Promise { at: set_for, missed: late, next, .. } = &mut event {
            *set_for = Some(rfc3339_in(at, &tz));
            *late = missed;
            *next =
                store.get(item.id).and_then(|after| after.next_due()).map(|t| rfc3339_in(t, &tz));
        }
        self.thread().append(Speaker::Host, None, event);
        self.journal_promise(item, "due");
        self.wakes().push(WakeKind::FollowUp {
            followup: item.label(),
            what: item.what.clone(),
            due_at: at.with_timezone(&tz).format("%Y-%m-%d %H:%M (%a)").to_string(),
            missed,
        });
        self.state_changed();
        tracing::info!(id = item.id, missed, "a promise came due");
    }

    async fn run_probe(&self, store: &FollowUpStore, item: &FollowUp, now: DateTime<Utc>) {
        let Some(probe) = &item.probe else { return };
        let seen = self.probe(probe).await;
        let before = match store.probed(
            item.id,
            seen.as_ref().map(|s| s.fingerprint.clone()).map_err(Clone::clone),
            now,
        ) {
            Ok(before) => before,
            Err(error) => {
                tracing::warn!(%error, id = item.id, "cannot record a probe run");
                return;
            }
        };
        let (Ok(seen), Some(before)) = (seen, before) else {
            // The first run only records what is there; a failed run changes nothing.
            return;
        };
        let Some((korean, english)) = seen.change_from(&before) else { return };
        let mut event = promise_event(item, "changed");
        if let TaskEvent::Promise { change, .. } = &mut event {
            *change = Some(korean);
        }
        self.thread().append(Speaker::Host, None, event);
        self.wakes().push(WakeKind::Probe {
            followup: item.label(),
            what: item.what.clone(),
            change: english,
        });
        self.state_changed();
        tracing::info!(id = item.id, "a probe saw a change");
    }

    /// Runs one probe, without the model.
    async fn probe(&self, probe: &Probe) -> Result<Seen, String> {
        match probe {
            Probe::Files { folder, pattern, recursive } => {
                let (folder, pattern, recursive) = (folder.clone(), pattern.clone(), *recursive);
                let lines = tokio::task::spawn_blocking(move || {
                    list_files(Path::new(&folder), &pattern, recursive)
                })
                .await
                .map_err(|error| error.to_string())??;
                Ok(Seen { fingerprint: lines.join("\n"), kind: SeenKind::Files })
            }
            Probe::Connector { tool, input } => {
                let toolbox = self.toolbox();
                let connections = toolbox.mcp.as_ref().ok_or("no connected services")?;
                let snapshot = connections.snapshot();
                match snapshot.find(tool) {
                    Some(found) if found.read_only => {}
                    Some(_) => return Err(format!("{tool} may change things now; not run")),
                    None => return Err(format!("{tool} is not connected")),
                }
                let output = snapshot.call(tool, input, PROBE_CALL_LIMIT).await?;
                if output.is_error {
                    return Err(format!("{tool} returned an error"));
                }
                let text = serde_json::to_string(&output.content).unwrap_or_default();
                let digest: String =
                    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
                Ok(Seen {
                    fingerprint: format!("sha256:{digest}"),
                    kind: SeenKind::Result { tool: tool.clone() },
                })
            }
        }
    }

    /// Whether the promises can be acted on: not after a change nobody announced.
    fn followups_trusted(&self) -> bool {
        let file = self.config_state().map(|c| c.path).or_else(security::config_file);
        let watched = security::register(self.dirs(), file.as_deref());
        for report in trust::scan(&watched) {
            match report {
                trust::Report::Tampered(change) => {
                    security::record(
                        &self.dirs().root,
                        &LogEntry::new("tamper", change.kind, &change.files, None, Some(change.id)),
                    );
                    let text = format!(
                        "Kairos의 보호된 파일({})이 Kairos를 거치지 않고 바뀜. 서랍 › 고급 › 보호에서 확인 필요.",
                        crate::security_api::kind_label(change.kind.as_str())
                    );
                    self.activity().emit(
                        "~security",
                        "Kairos",
                        kairos_core::notify::Kind::Security,
                        &text,
                    );
                }
                trust::Report::Adopted(change) => security::record(
                    &self.dirs().root,
                    &LogEntry::new("edited", change.kind, &change.files, None, None),
                ),
            }
        }
        !trust::is_untrusted(self.followups().path())
    }

    /// The promises due before the end of the owner's day, and those waiting out quiet hours.
    pub(crate) fn due_today(&self, now: DateTime<Utc>) -> Vec<FollowUp> {
        let tz = self.toolbox().clock.zone();
        let today = now.with_timezone(&tz).date_naive();
        self.followups()
            .active()
            .into_iter()
            .filter(|item| {
                item.held
                    || item.next_due().is_some_and(|at| at.with_timezone(&tz).date_naive() == today)
            })
            .collect()
    }

    /// The owner changes a promise.
    fn change_promise(
        &self,
        id: u64,
        action: &str,
        change: impl FnOnce(&FollowUpStore, &Tz, DateTime<Utc>) -> Result<FollowUp, StoreError>,
    ) -> Result<FollowUp, StoreError> {
        let store = self.followups();
        let now = self.toolbox().clock.now_utc();
        let zone = store.get(id).map_or_else(|| self.toolbox().clock.zone(), |f| f.zone());
        let after = change(&store, &zone, now)?;
        self.thread().append(Speaker::Owner, None, promise_event(&after, action));
        self.journal_promise(&after, action);
        self.state_changed();
        Ok(after)
    }
}

// ----- the API ------------------------------------------------------------------------------

/// A promise as 오늘 shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct FollowUpView {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    /// `F-3`.
    pub label: String,
    pub what: String,
    /// `active`, `done` or `cancelled`.
    pub state: String,
    /// When it comes due next (RFC 3339).
    #[cfg_attr(test, ts(optional = nullable))]
    pub next: Option<String>,
    /// A one-time promise's time, local `YYYY-MM-DDTHH:MM`, for editing it.
    #[cfg_attr(test, ts(optional = nullable))]
    pub when: Option<String>,
    /// How it repeats, in words.
    #[cfg_attr(test, ts(optional = nullable))]
    pub every: Option<String>,
    /// What it watches, in words.
    #[cfg_attr(test, ts(optional = nullable))]
    pub watch: Option<String>,
    /// Why its probe last failed.
    #[cfg_attr(test, ts(optional = nullable))]
    pub watch_error: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub until: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub snoozed_until: Option<String>,
    /// It came due in quiet hours and waits for them to end.
    pub held: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub fired: u32,
    #[cfg_attr(test, ts(optional = nullable))]
    pub last_fired_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&FollowUp> for FollowUpView {
    fn from(item: &FollowUp) -> Self {
        let tz = item.zone();
        Self {
            id: item.id,
            label: item.label(),
            what: item.what.clone(),
            state: match item.state {
                Kept::Active => "active",
                Kept::Done => "done",
                Kept::Cancelled => "cancelled",
            }
            .to_owned(),
            next: item.next_due().map(|t| rfc3339_in(t, &tz)),
            when: match &item.rule {
                Some(Rule::Once { at }) => Some(at.clone()),
                _ => None,
            },
            every: item.rule.as_ref().and_then(rule_words),
            watch: item.probe.as_ref().map(watch_words),
            watch_error: item.probe_error.clone(),
            until: item.until.clone(),
            snoozed_until: item.snoozed_until.clone(),
            held: item.held,
            fired: item.fired,
            last_fired_at: item.last_fired_at.clone(),
            created_at: item.created_at.clone(),
            updated_at: item.updated_at.clone(),
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct FollowUpsView {
    /// Kept now, soonest first.
    pub active: Vec<FollowUpView>,
    /// The last ones kept or cancelled, newest first.
    pub ended: Vec<FollowUpView>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "FollowUpPatch"))]
#[derive(Debug, Deserialize)]
pub struct PatchBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub what: Option<String>,
    /// A one-time promise's new time, local `YYYY-MM-DDTHH:MM`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub when: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "SnoozeBody"))]
#[derive(Debug, Deserialize)]
pub struct SnoozeBody {
    /// Put off by this many minutes from now.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable, type = "number"))]
    pub minutes: Option<u32>,
    /// Or until this local time, `YYYY-MM-DDTHH:MM`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub until: Option<String>,
}

fn store_error(failure: &StoreError) -> Response {
    match failure {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "해당 약속 없음."),
        StoreError::Invalid(message) if message.contains("no longer kept") => {
            error(StatusCode::CONFLICT, "이미 지켰거나 취소한 약속.")
        }
        StoreError::Invalid(message) if message.contains("passed") => {
            error(StatusCode::BAD_REQUEST, "이미 지난 시간.")
        }
        StoreError::Invalid(message) if message.contains("empty") => {
            error(StatusCode::BAD_REQUEST, "약속 내용 입력 필요.")
        }
        StoreError::Invalid(_) | StoreError::Limit(_) => {
            error(StatusCode::BAD_REQUEST, "약속 변경 실패. 시간과 내용 확인 필요.")
        }
        StoreError::Io(_) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, "약속 저장 실패. 로그 확인 필요.")
        }
    }
}

pub async fn list(State(state): State<AppState>) -> Json<FollowUpsView> {
    let all = state.tasks().followups().list();
    let mut active: Vec<&FollowUp> = all.iter().filter(|f| f.is_active()).collect();
    active.sort_by_key(|f| (f.next_due().is_none(), f.next_due(), f.id));
    let mut ended: Vec<&FollowUp> = all.iter().filter(|f| !f.is_active()).collect();
    ended.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    ended.truncate(10);
    Json(FollowUpsView {
        active: active.into_iter().map(FollowUpView::from).collect(),
        ended: ended.into_iter().map(FollowUpView::from).collect(),
    })
}

pub async fn edit(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<PatchBody>,
) -> Response {
    let changed = state.tasks().change_promise(id, "edited", |store, zone, now| {
        let rule = match body.when.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            Some(when) => {
                if local_moment(when, zone).is_none() {
                    return Err(StoreError::Invalid("bad time".to_owned()));
                }
                Some(Some(Rule::Once { at: when.to_owned() }))
            }
            None => None,
        };
        let patch = Patch { what: body.what.clone(), rule, until: None };
        store.edit(id, patch, &Origin::user(), now)
    });
    match changed {
        Ok(item) => Json(FollowUpView::from(&item)).into_response(),
        Err(failure) => store_error(&failure),
    }
}

pub async fn snooze(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<SnoozeBody>,
) -> Response {
    let changed = state.tasks().change_promise(id, "snoozed", |store, zone, now| {
        let until = match (body.minutes, body.until.as_deref()) {
            (Some(minutes), _) if (1..=60 * 24 * 30).contains(&minutes) => {
                now + chrono::Duration::minutes(i64::from(minutes))
            }
            (None, Some(text)) => local_moment(text, zone)
                .ok_or_else(|| StoreError::Invalid("bad time".to_owned()))?,
            _ => return Err(StoreError::Invalid("bad time".to_owned())),
        };
        store.snooze(id, until, &Origin::user(), now)
    });
    match changed {
        Ok(item) => Json(FollowUpView::from(&item)).into_response(),
        Err(failure) => store_error(&failure),
    }
}

pub async fn cancel(State(state): State<AppState>, UrlPath(id): UrlPath<u64>) -> Response {
    let changed = state
        .tasks()
        .change_promise(id, "cancelled", |store, _, now| store.cancel(id, &Origin::user(), now));
    match changed {
        Ok(item) => Json(FollowUpView::from(&item)).into_response(),
        Err(failure) => store_error(&failure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_watches_are_said_in_korean() {
        assert_eq!(
            rule_words(&Rule::Daily { time: "09:00".into() }).as_deref(),
            Some("매일 09:00")
        );
        assert_eq!(
            rule_words(&Rule::Weekly { days: vec![1, 5], time: "08:30".into() }).as_deref(),
            Some("매주 월·금 08:30")
        );
        assert_eq!(
            rule_words(&Rule::Interval { minutes: 120, anchor: None }).as_deref(),
            Some("2시간마다")
        );
        assert_eq!(rule_words(&Rule::Once { at: "2026-11-27T10:00".into() }), None);
        let folder = std::env::temp_dir().join("다운로드").display().to_string();
        let files = Probe::Files { folder, pattern: "*계약*".into(), recursive: false };
        assert_eq!(watch_words(&files), "다운로드의 ‘*계약*’ 파일");
        let tool =
            Probe::Connector { tool: "mcp__mail__list_inbox".into(), input: serde_json::json!({}) };
        assert_eq!(watch_words(&tool), "mail의 list_inbox 결과");
    }

    #[test]
    fn a_files_probe_counts_new_and_changed_matches_but_not_removals() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("견적서.pdf"), "a").expect("file");
        fs::write(dir.path().join("한빛_계약서.pdf.crdownload"), "a").expect("partial");
        fs::write(dir.path().join("~$계약서.docx"), "a").expect("lock");
        let before = list_files(dir.path(), "*계약*", false).expect("listed");
        assert!(before.is_empty(), "{before:?}");
        fs::write(dir.path().join("한빛_계약서.pdf"), "contract").expect("file");
        let after = list_files(dir.path(), "*계약*", false).expect("listed").join("\n");
        let seen = Seen { fingerprint: after.clone(), kind: SeenKind::Files };
        let (korean, english) = seen.change_from(&before.join("\n")).expect("a change");
        assert_eq!(korean, "새 파일: 한빛_계약서.pdf");
        assert_eq!(english, "new: 한빛_계약서.pdf");
        // Moved away (by Kairos, say): nothing to wake for.
        fs::remove_file(dir.path().join("한빛_계약서.pdf")).expect("moved");
        let gone = list_files(dir.path(), "*계약*", false).expect("listed").join("\n");
        let seen = Seen { fingerprint: gone, kind: SeenKind::Files };
        assert!(seen.change_from(&after).is_none());
        assert!(list_files(&dir.path().join("없음"), "*", false).is_err());
    }
}
