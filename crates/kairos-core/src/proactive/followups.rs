//! Follow-ups: the promises Kairos makes ("금요일 10시에 확인할게요", "계약서가 오면 알려 드릴게요")
//! as durable records in `followups.json` of the data directory, with their change history.
//!
//! A follow-up holds what to do or check, in his words, and when: a time (`when`), a rule
//! (`every`), an end (`until`), and optionally one probe the host runs on a timer without the
//! model (a folder's matching files, or one read-only call of a connected tool). Time rules are
//! the schedule rules of `schedule.rs`, kept in the owner's zone. The record also holds what the
//! host needs to survive a restart without firing twice: `anchor_at`, the moment up to which
//! occurrences are handled, and the probe's last result.
//!
//! The stored schedules of earlier versions (`schedules.json`) are carried over once.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Origin, StoreError, block,
    journal::Journal,
    one_line, read_json,
    schedule::{Due, GRACE, Rule, Timing, due},
    with_lock, write_json,
};

pub const FILE: &str = "followups.json";
/// The stored schedules of earlier versions, carried over once and then set aside.
pub const OLD_FILE: &str = "schedules.json";
/// Most promises kept at a time.
pub const MAX_ACTIVE: usize = 50;
pub const MAX_WHAT_CHARS: usize = 2000;
/// How often a probe is run.
pub const PROBE_EVERY: Duration = Duration::minutes(5);
const MAX_PATTERN_CHARS: usize = 200;
const MAX_FOLDER_CHARS: usize = 500;

/// The one check a follow-up may carry: run by the host on a timer, never by the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Probe {
    /// The files in a folder whose names match `pattern` (`*` and `?`, any case).
    Files {
        folder: String,
        pattern: String,
        #[serde(default)]
        recursive: bool,
    },
    /// One call of a connected tool that only reads.
    Connector {
        tool: String,
        #[serde(default)]
        input: Value,
    },
}

impl Probe {
    /// A short English description, for the model and the logs.
    pub fn describe(&self) -> String {
        match self {
            Self::Files { folder, pattern, recursive } => format!(
                "files matching {pattern} in {folder}{}",
                if *recursive { " and its subfolders" } else { "" }
            ),
            Self::Connector { tool, .. } => format!("the result of {tool}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    /// Kept: a one-time promise came due, or its `until` passed.
    Done,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowUp {
    pub id: u64,
    /// What to do or check when it comes due, standing on its own.
    pub what: String,
    /// When it comes due: once, or by a rule. None for a promise kept by its probe alone.
    #[serde(default)]
    pub rule: Option<Rule>,
    /// After this moment (RFC 3339) it is kept and comes due no more.
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub probe: Option<Probe>,
    /// The IANA zone its times are in.
    pub zone: String,
    pub state: State,
    pub created_at: String,
    pub updated_at: String,
    /// How it was made: `said` (in a clean session), `approved` (on a card), `migrated`.
    #[serde(default)]
    pub source: String,
    /// The session or job that made it.
    #[serde(default)]
    pub task: Option<String>,
    /// Occurrences up to this moment are handled (RFC 3339).
    pub anchor_at: String,
    /// Put off by the owner: it comes due once at this moment, and nothing before it.
    #[serde(default)]
    pub snoozed_until: Option<String>,
    /// It came due in quiet hours and waits for them to end.
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub fired: u32,
    #[serde(default)]
    pub last_fired_at: Option<String>,
    /// The probe's last result, as a fingerprint.
    #[serde(default)]
    pub probe_seen: Option<String>,
    #[serde(default)]
    pub probe_checked_at: Option<String>,
    /// Why the last probe run failed, if it did.
    #[serde(default)]
    pub probe_error: Option<String>,
    /// The owner's last message in the thread when this last spoke to him, so an unanswered
    /// message is not repeated.
    #[serde(default)]
    pub spoke_after: Option<u64>,
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.with_timezone(&Utc))
}

impl FollowUp {
    /// `F-3`.
    pub fn label(&self) -> String {
        format!("F-{}", self.id)
    }

    pub fn is_active(&self) -> bool {
        self.state == State::Active
    }

    pub fn anchor(&self) -> DateTime<Utc> {
        parse_time(&self.anchor_at).unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
    }

    pub fn zone(&self) -> Tz {
        self.zone.parse().unwrap_or(Tz::UTC)
    }

    fn ended_by(&self, now: DateTime<Utc>) -> bool {
        self.until.as_deref().and_then(parse_time).is_some_and(|until| now > until)
    }

    /// The next time it comes due, if it is active and has one.
    pub fn next_due(&self) -> Option<DateTime<Utc>> {
        if !self.is_active() {
            return None;
        }
        if let Some(snoozed) = self.snoozed_until.as_deref().and_then(parse_time) {
            return Some(snoozed);
        }
        let next = self.rule.as_ref()?.next_after(self.anchor(), &self.zone()).ok().flatten()?;
        let until = self.until.as_deref().and_then(parse_time);
        until.is_none_or(|until| next <= until).then_some(next)
    }

    /// What the host does with it at `now`: nothing, fire it once (an occurrence that came, or
    /// the end of a snooze), or end it (its `until` passed).
    pub fn due(&self, now: DateTime<Utc>) -> Due {
        if !self.is_active() {
            return Due::Idle;
        }
        if let Some(snoozed) = self.snoozed_until.as_deref().and_then(parse_time) {
            return if now >= snoozed {
                Due::Fire { at: snoozed, missed: now - snoozed > GRACE }
            } else {
                Due::Idle
            };
        }
        let Some(rule) = &self.rule else { return Due::Idle };
        let timing =
            Timing { rule, enabled: true, catch_up: true, anchor: self.anchor(), pending: false };
        match due(&timing, now, &self.zone()) {
            // An occurrence after its end does not count.
            Ok(Due::Fire { at, .. }) if self.ended_by(at) => Due::Skip { at },
            Ok(other) => other,
            Err(_) => Due::Idle,
        }
    }

    /// Whether its probe should run at `now`.
    pub fn probe_due(&self, now: DateTime<Utc>) -> bool {
        if !self.is_active() || self.probe.is_none() {
            return false;
        }
        if self.snoozed_until.as_deref().and_then(parse_time).is_some_and(|until| now < until) {
            return false;
        }
        self.probe_checked_at
            .as_deref()
            .and_then(parse_time)
            .is_none_or(|checked| now - checked >= PROBE_EVERY || now < checked)
    }

    /// Whether its `until` passed and nothing more can come of it.
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        self.is_active() && self.ended_by(now)
    }
}

/// What the model or the owner gives to make a promise.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub what: String,
    pub rule: Option<Rule>,
    pub until: Option<DateTime<Utc>>,
    pub probe: Option<Probe>,
    pub source: String,
    pub task: Option<String>,
}

/// Changes the owner makes. Absent fields stay; `rule: Some(None)` takes the time away (only
/// for a promise with a probe).
#[derive(Debug, Clone, Default)]
pub struct Patch {
    pub what: Option<String>,
    pub rule: Option<Option<Rule>>,
    pub until: Option<Option<DateTime<Utc>>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    items: Vec<FollowUp>,
}

#[derive(Debug, Clone)]
pub struct FollowUpStore {
    root: PathBuf,
    path: PathBuf,
    journal: Journal,
}

fn clean_what(what: &str) -> Result<String, StoreError> {
    let what = what.trim();
    if what.is_empty() {
        return Err(StoreError::Invalid("`what` must not be empty".to_owned()));
    }
    if what.chars().count() > MAX_WHAT_CHARS {
        return Err(StoreError::Invalid(format!("`what` is over {MAX_WHAT_CHARS} characters")));
    }
    Ok(block(what, MAX_WHAT_CHARS))
}

fn check_probe(probe: &Probe) -> Result<Probe, StoreError> {
    match probe {
        Probe::Files { folder, pattern, recursive } => {
            let folder = folder.trim();
            let pattern = pattern.trim();
            if folder.is_empty() || folder.chars().count() > MAX_FOLDER_CHARS {
                return Err(StoreError::Invalid("the probe needs a folder".to_owned()));
            }
            if !Path::new(folder).is_absolute() {
                return Err(StoreError::Invalid("the probe's folder must be absolute".to_owned()));
            }
            if pattern.is_empty()
                || pattern.chars().count() > MAX_PATTERN_CHARS
                || pattern.contains(['/', '\\'])
            {
                return Err(StoreError::Invalid(
                    "the probe's pattern is one file name with * and ?, no folders".to_owned(),
                ));
            }
            Ok(Probe::Files {
                folder: folder.to_owned(),
                pattern: pattern.to_owned(),
                recursive: *recursive,
            })
        }
        Probe::Connector { tool, input } => {
            if !tool.starts_with("mcp__") {
                return Err(StoreError::Invalid(
                    "a probe calls a connected tool (mcp__server__tool)".to_owned(),
                ));
            }
            Ok(Probe::Connector { tool: tool.clone(), input: input.clone() })
        }
    }
}

fn check_rule(rule: &Rule, now: DateTime<Utc>, tz: &Tz) -> Result<(), StoreError> {
    rule.check(now, tz).map_err(|error| StoreError::Invalid(error.to_string()))
}

/// A local date (`2026-11-28`, the end of that day) or date and time (`2026-11-28T18:00`) in
/// `tz`, as the end of a promise.
pub fn parse_until(text: &str, tz: &Tz) -> Result<DateTime<Utc>, StoreError> {
    let text = text.trim();
    let bad = || {
        StoreError::Invalid(format!(
            "`until` must look like 2026-12-01 or 2026-12-01T18:00, got {text:?}"
        ))
    };
    let naive = if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        date.and_hms_opt(23, 59, 0).ok_or_else(bad)?
    } else {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M").map_err(|_| bad())?
    };
    tz.from_local_datetime(&naive).earliest().map(|t| t.with_timezone(&Utc)).ok_or_else(bad)
}

impl FollowUpStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            path: root.join(FILE),
            journal: Journal::new(root, "followups"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Every promise, newest last.
    pub fn list(&self) -> Vec<FollowUp> {
        with_lock(&self.path, || read_json::<Stored>(&self.path).items)
    }

    pub fn active(&self) -> Vec<FollowUp> {
        self.list().into_iter().filter(FollowUp::is_active).collect()
    }

    pub fn get(&self, id: u64) -> Option<FollowUp> {
        self.list().into_iter().find(|f| f.id == id)
    }

    fn modify<T>(
        &self,
        change: impl FnOnce(&mut Vec<FollowUp>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        with_lock(&self.path, || {
            let mut stored = read_json::<Stored>(&self.path);
            let out = change(&mut stored.items)?;
            write_json(&self.path, &stored)?;
            Ok(out)
        })
    }

    /// Makes a promise. The same promise, still active, is returned instead of a second one.
    pub fn create(
        &self,
        spec: Spec,
        origin: &Origin,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<FollowUp, StoreError> {
        let what = clean_what(&spec.what)?;
        if spec.rule.is_none() && spec.probe.is_none() {
            return Err(StoreError::Invalid(
                "a promise needs a time (`when` or `every`) or a probe".to_owned(),
            ));
        }
        if let Some(rule) = &spec.rule {
            check_rule(rule, now, tz)?;
        }
        if spec.until.is_some_and(|until| until <= now) {
            return Err(StoreError::Invalid("`until` has already passed".to_owned()));
        }
        let probe = spec.probe.as_ref().map(check_probe).transpose()?;
        let rule = spec.rule.map(|rule| rule.with_anchor(now));
        let made = self.modify(|items| {
            if let Some(same) = items
                .iter()
                .find(|f| f.is_active() && f.what == what && f.rule == rule && f.probe == probe)
            {
                return Ok((same.clone(), false));
            }
            if items.iter().filter(|f| f.is_active()).count() >= MAX_ACTIVE {
                return Err(StoreError::Limit(format!("at most {MAX_ACTIVE} promises at a time")));
            }
            let id = items.iter().map(|f| f.id).max().unwrap_or(0) + 1;
            let stamp = now.to_rfc3339();
            let made = FollowUp {
                id,
                what,
                rule,
                until: spec.until.map(|t| t.to_rfc3339()),
                probe,
                zone: tz.name().to_owned(),
                state: State::Active,
                created_at: stamp.clone(),
                updated_at: stamp.clone(),
                source: spec.source,
                task: spec.task,
                anchor_at: stamp,
                snoozed_until: None,
                held: false,
                fired: 0,
                last_fired_at: None,
                probe_seen: None,
                probe_checked_at: None,
                probe_error: None,
                spoke_after: None,
            };
            items.push(made.clone());
            Ok((made, true))
        })?;
        let (made, new) = made;
        if new {
            self.journal.record(origin, "create", &made.label(), None::<&FollowUp>, Some(&made));
        }
        Ok(made)
    }

    /// The owner changes what it says or when.
    pub fn edit(
        &self,
        id: u64,
        patch: Patch,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<FollowUp, StoreError> {
        let (before, after) = self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            if !item.is_active() {
                return Err(StoreError::Invalid("this promise is no longer kept".to_owned()));
            }
            let before = item.clone();
            let mut next = item.clone();
            let tz = next.zone();
            if let Some(what) = &patch.what {
                next.what = clean_what(what)?;
            }
            if let Some(rule) = &patch.rule {
                match rule {
                    Some(rule) => {
                        check_rule(rule, now, &tz)?;
                        if next.rule.as_ref() != Some(rule) {
                            // A new time counts from now, so a change never fires at once.
                            next.rule = Some(rule.clone().with_anchor(now));
                            next.anchor_at = now.to_rfc3339();
                            next.snoozed_until = None;
                            next.held = false;
                        }
                    }
                    None if next.probe.is_none() => {
                        return Err(StoreError::Invalid(
                            "a promise without a probe needs a time".to_owned(),
                        ));
                    }
                    None => next.rule = None,
                }
            }
            if let Some(until) = patch.until {
                if until.is_some_and(|until| until <= now) {
                    return Err(StoreError::Invalid("`until` has already passed".to_owned()));
                }
                next.until = until.map(|t| t.to_rfc3339());
            }
            next.updated_at = now.to_rfc3339();
            *item = next.clone();
            Ok((before, next))
        })?;
        self.journal.record(origin, "edit", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Puts it off: it comes due once at `until`, and nothing comes before.
    pub fn snooze(
        &self,
        id: u64,
        until: DateTime<Utc>,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<FollowUp, StoreError> {
        if until <= now {
            return Err(StoreError::Invalid("that time has already passed".to_owned()));
        }
        let (before, after) = self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            if !item.is_active() {
                return Err(StoreError::Invalid("this promise is no longer kept".to_owned()));
            }
            let before = item.clone();
            item.snoozed_until = Some(until.to_rfc3339());
            item.held = false;
            // What would have come before the new time is skipped, not caught up.
            if until.to_rfc3339() > item.anchor_at {
                item.anchor_at = until.to_rfc3339();
            }
            item.updated_at = now.to_rfc3339();
            Ok((before, item.clone()))
        })?;
        self.journal.record(origin, "snooze", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    pub fn cancel(
        &self,
        id: u64,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<FollowUp, StoreError> {
        let (before, after) = self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            if !item.is_active() {
                return Err(StoreError::Invalid("this promise is no longer kept".to_owned()));
            }
            let before = item.clone();
            item.state = State::Cancelled;
            item.held = false;
            item.updated_at = now.to_rfc3339();
            Ok((before, item.clone()))
        })?;
        self.journal.record(origin, "cancel", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// The occurrence at `at` is handled: recorded before anything acts on it, so a restart
    /// never fires it twice. A one-time promise without a probe is then kept (done).
    pub fn fired(
        &self,
        id: u64,
        at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<FollowUp, StoreError> {
        let (before, after, ended) = self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            let before = item.clone();
            if at.to_rfc3339() > item.anchor_at {
                item.anchor_at = at.to_rfc3339();
            }
            item.snoozed_until = None;
            item.held = false;
            item.fired += 1;
            item.last_fired_at = Some(now.to_rfc3339());
            let once = matches!(item.rule, Some(Rule::Once { .. }) | None);
            let ended = item.probe.is_none() && (once || item.next_due().is_none());
            if ended {
                item.state = State::Done;
            }
            Ok((before, item.clone(), ended))
        })?;
        if ended {
            self.journal.record(
                &Origin::system(),
                "kept",
                &after.label(),
                Some(&before),
                Some(&after),
            );
        }
        Ok(after)
    }

    /// An occurrence passed without firing (its end came first): move on.
    pub fn skip(&self, id: u64, at: DateTime<Utc>) -> Result<(), StoreError> {
        self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            if at.to_rfc3339() > item.anchor_at {
                item.anchor_at = at.to_rfc3339();
            }
            Ok(())
        })
    }

    /// Its `until` passed: kept.
    pub fn finish(&self, id: u64, now: DateTime<Utc>) -> Result<(), StoreError> {
        let (before, after) = self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            let before = item.clone();
            item.state = State::Done;
            item.held = false;
            item.updated_at = now.to_rfc3339();
            Ok((before, item.clone()))
        })?;
        self.journal.record(&Origin::system(), "kept", &after.label(), Some(&before), Some(&after));
        Ok(())
    }

    /// It came due in quiet hours (or they ended).
    pub fn set_held(&self, id: u64, held: bool) -> Result<(), StoreError> {
        self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            item.held = held;
            Ok(())
        })
    }

    /// Records a probe run: its fingerprint, or why it failed. Returns the fingerprint seen
    /// before, so the caller can tell a change.
    pub fn probed(
        &self,
        id: u64,
        result: Result<String, String>,
        now: DateTime<Utc>,
    ) -> Result<Option<String>, StoreError> {
        self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            let before = item.probe_seen.clone();
            item.probe_checked_at = Some(now.to_rfc3339());
            match result {
                Ok(fingerprint) => {
                    item.probe_seen = Some(fingerprint);
                    item.probe_error = None;
                }
                Err(error) => item.probe_error = Some(one_line(&error, 300)),
            }
            Ok(before)
        })
    }

    /// It spoke to him; his last message then was `owner_seq`.
    pub fn spoke(&self, id: u64, owner_seq: u64) -> Result<(), StoreError> {
        self.modify(|items| {
            let item = items.iter_mut().find(|f| f.id == id).ok_or(StoreError::NotFound)?;
            item.spoke_after = Some(owner_seq);
            Ok(())
        })
    }

    /// Carries the stored schedules of earlier versions over once: each becomes a promise with
    /// the same rule and anchor (a paused one is kept as cancelled), then the old file is set
    /// aside. Returns how many were carried.
    pub fn migrate(&self, now: DateTime<Utc>, tz: &Tz) -> usize {
        let old = self.root.join(OLD_FILE);
        let Ok(text) = std::fs::read_to_string(&old) else { return 0 };
        let items: Vec<Value> = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("items").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        let mut carried = Vec::new();
        let result = self.modify(|stored| {
            for item in &items {
                let field = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
                let Some(rule) =
                    item.get("rule").and_then(|r| serde_json::from_value::<Rule>(r.clone()).ok())
                else {
                    continue;
                };
                let prompt = field("prompt").trim();
                if prompt.is_empty() {
                    continue;
                }
                let name = field("name").trim();
                let what = if name.is_empty() || prompt.starts_with(name) {
                    prompt.to_owned()
                } else {
                    format!("{name}: {prompt}")
                };
                let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let id = stored.iter().map(|f| f.id).max().unwrap_or(0) + 1;
                let stamp = now.to_rfc3339();
                let anchor = Some(field("anchor_at"))
                    .filter(|a| parse_time(a).is_some())
                    .map_or_else(|| stamp.clone(), str::to_owned);
                let made = FollowUp {
                    id,
                    what: block(&what, MAX_WHAT_CHARS),
                    rule: Some(rule),
                    until: None,
                    probe: None,
                    zone: tz.name().to_owned(),
                    state: if enabled { State::Active } else { State::Cancelled },
                    created_at: Some(field("created_at"))
                        .filter(|a| !a.is_empty())
                        .map_or_else(|| stamp.clone(), str::to_owned),
                    updated_at: stamp,
                    source: "migrated".to_owned(),
                    task: None,
                    anchor_at: anchor,
                    snoozed_until: None,
                    held: false,
                    fired: 0,
                    last_fired_at: Some(field("last_fired_at"))
                        .filter(|a| !a.is_empty())
                        .map(str::to_owned),
                    probe_seen: None,
                    probe_checked_at: None,
                    probe_error: None,
                    spoke_after: None,
                };
                stored.push(made.clone());
                carried.push(made);
            }
            Ok(())
        });
        if let Err(error) = result {
            tracing::warn!(%error, "cannot carry the old schedules over");
            return 0;
        }
        for made in &carried {
            self.journal.record(
                &Origin::system(),
                "migrate",
                &made.label(),
                None::<&FollowUp>,
                Some(made),
            );
        }
        if let Err(error) = std::fs::rename(&old, self.root.join("schedules.migrated.json")) {
            tracing::warn!(%error, "cannot set the old schedules aside");
        }
        tracing::info!(carried = carried.len(), "old schedules carried over to promises");
        carried.len()
    }
}

/// Whether a file name matches a pattern of `*` (any run) and `?` (one character), ignoring
/// case.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(at) = star {
            p = at + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use chrono_tz::Asia::Seoul;

    use super::*;

    fn store() -> (tempfile::TempDir, FollowUpStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = FollowUpStore::new(dir.path());
        (dir, store)
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).expect("time").with_timezone(&Utc)
    }

    /// Wednesday 2026-11-25 14:32 in Seoul.
    fn now() -> DateTime<Utc> {
        utc("2026-11-25T14:32:10+09:00")
    }

    fn friday() -> Spec {
        Spec {
            what: "세무사 답장 확인".to_owned(),
            rule: Some(Rule::Once { at: "2026-11-27T10:00".to_owned() }),
            until: None,
            probe: None,
            source: "said".to_owned(),
            task: Some("desk".to_owned()),
        }
    }

    #[test]
    fn a_promise_comes_due_once_at_its_time_in_the_owners_zone() {
        let (dir, store) = store();
        let made = store.create(friday(), &Origin::claude("desk"), now(), &Seoul).expect("made");
        assert_eq!((made.id, made.label().as_str(), made.zone.as_str()), (1, "F-1", "Asia/Seoul"));
        let at = utc("2026-11-27T10:00:00+09:00");
        assert_eq!(made.next_due(), Some(at));
        assert_eq!(made.due(at - Duration::minutes(1)), Due::Idle);
        // The app was off past it: it fires at start, missed, stating its own time.
        let late = utc("2026-11-27T13:05:00+09:00");
        assert_eq!(made.due(late), Due::Fire { at, missed: true });
        let kept = store.fired(made.id, at, late).expect("fired");
        assert_eq!(kept.state, State::Done);
        let again = FollowUpStore::new(dir.path()).get(made.id).expect("stored");
        assert_eq!(again.due(late + Duration::days(1)), Due::Idle);
        // The same promise twice is one record.
        let other = store.create(friday(), &Origin::claude("desk"), now(), &Seoul).expect("made");
        assert_eq!(other.id, 2, "the first one is kept, so a new one is made");
        assert_eq!(store.create(friday(), &Origin::user(), now(), &Seoul).expect("same").id, 2);
        let history: Vec<String> = store
            .journal()
            .read(10)
            .iter()
            .filter_map(|e| e["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(history, ["create", "kept", "create"]);
    }

    #[test]
    fn edit_snooze_and_cancel_keep_a_history() {
        let (_dir, store) = store();
        let made = store.create(friday(), &Origin::claude("desk"), now(), &Seoul).expect("made");
        let patch = Patch {
            what: Some("세무사 답장 확인하고 없으면 재촉 초안".to_owned()),
            rule: Some(Some(Rule::Once { at: "2026-11-27T11:00".to_owned() })),
            until: None,
        };
        let edited = store.edit(made.id, patch, &Origin::user(), now()).expect("edited");
        assert_eq!(edited.next_due(), Some(utc("2026-11-27T11:00:00+09:00")));
        let later = utc("2026-11-27T15:00:00+09:00");
        let snoozed = store.snooze(made.id, later, &Origin::user(), now()).expect("snoozed");
        assert_eq!(snoozed.due(utc("2026-11-27T11:30:00+09:00")), Due::Idle, "put off");
        assert_eq!(snoozed.due(later), Due::Fire { at: later, missed: false });
        store.cancel(made.id, &Origin::user(), now()).expect("cancelled");
        assert!(store.cancel(made.id, &Origin::user(), now()).is_err());
        assert!(store.active().is_empty());
        let actions: Vec<String> = store
            .journal()
            .read(10)
            .iter()
            .filter_map(|e| e["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(actions, ["create", "edit", "snooze", "cancel"]);
        assert_eq!(store.journal().read(10)[3]["origin"], "user");
    }

    #[test]
    fn bad_promises_are_refused() {
        let (_dir, store) = store();
        let past =
            Spec { rule: Some(Rule::Once { at: "2026-11-01T10:00".to_owned() }), ..friday() };
        assert!(store.create(past, &Origin::user(), now(), &Seoul).is_err());
        let nothing = Spec { rule: None, ..friday() };
        assert!(store.create(nothing, &Origin::user(), now(), &Seoul).is_err());
        let relative = Spec {
            rule: None,
            probe: Some(Probe::Files {
                folder: "Downloads".to_owned(),
                pattern: "*.pdf".to_owned(),
                recursive: false,
            }),
            ..friday()
        };
        assert!(store.create(relative, &Origin::user(), now(), &Seoul).is_err());
        let ended = Spec { until: Some(now() - Duration::hours(1)), ..friday() };
        assert!(store.create(ended, &Origin::user(), now(), &Seoul).is_err());
        assert!(store.list().is_empty());
    }

    #[test]
    fn a_daily_promise_stops_at_its_end() {
        let (_dir, store) = store();
        let until = parse_until("2026-11-27", &Seoul).expect("until");
        let spec = Spec {
            rule: Some(Rule::Daily { time: "09:00".to_owned() }),
            until: Some(until),
            ..friday()
        };
        let made = store.create(spec, &Origin::user(), now(), &Seoul).expect("made");
        let thursday = utc("2026-11-26T09:00:00+09:00");
        assert_eq!(made.due(thursday), Due::Fire { at: thursday, missed: false });
        let made = store.fired(made.id, thursday, thursday).expect("fired");
        assert!(made.is_active());
        let friday = utc("2026-11-27T09:00:00+09:00");
        let made = store.fired(made.id, friday, friday).expect("fired");
        assert_eq!(made.state, State::Done, "nothing comes after its end");
    }

    #[test]
    fn a_probe_runs_every_few_minutes_and_remembers_what_it_saw() {
        let (dir, store) = store();
        let spec = Spec {
            rule: None,
            probe: Some(Probe::Files {
                folder: dir.path().display().to_string(),
                pattern: "*계약*".to_owned(),
                recursive: false,
            }),
            ..friday()
        };
        let made = store.create(spec, &Origin::user(), now(), &Seoul).expect("made");
        assert!(made.probe_due(now()));
        assert_eq!(store.probed(made.id, Ok("a".to_owned()), now()).expect("probed"), None);
        let made = store.get(made.id).expect("stored");
        assert!(!made.probe_due(now() + Duration::minutes(1)));
        assert!(made.probe_due(now() + PROBE_EVERY));
        let seen = store.probed(made.id, Ok("b".to_owned()), now() + PROBE_EVERY).expect("probed");
        assert_eq!(seen.as_deref(), Some("a"));
        assert_eq!(made.due(now() + Duration::days(3)), Due::Idle, "no time of its own");
    }

    #[test]
    fn the_old_schedules_are_carried_over_once() {
        let (dir, store) = store();
        let old = r#"{"items":[
            {"id":"s1","name":"아침 정리","prompt":"메일함 정리","rule":{"kind":"daily","time":"09:00"},
             "created_at":"2026-11-01T00:00:00Z","updated_at":"2026-11-01T00:00:00Z","anchor_at":"2026-11-24T00:00:00Z"},
            {"id":"s2","name":"x","prompt":"쉬는 것","rule":{"kind":"daily","time":"10:00"},"enabled":false,
             "created_at":"2026-11-01T00:00:00Z","updated_at":"2026-11-01T00:00:00Z","anchor_at":"2026-11-01T00:00:00Z"}]}"#;
        std::fs::write(dir.path().join(OLD_FILE), old).expect("write");
        assert_eq!(store.migrate(now(), &Seoul), 2);
        let all = store.list();
        assert_eq!(all[0].what, "아침 정리: 메일함 정리");
        assert_eq!(all[0].anchor_at, "2026-11-24T00:00:00Z");
        assert!(all[0].is_active() && all[1].state == State::Cancelled);
        assert!(!dir.path().join(OLD_FILE).exists());
        assert_eq!(store.migrate(now(), &Seoul), 0, "once");
    }

    #[test]
    fn names_match_patterns_in_any_case() {
        assert!(name_matches("*계약*", "한빛_계약서.pdf"));
        assert!(name_matches("*.PDF", "a.pdf"));
        assert!(name_matches("영수증_????.jpg", "영수증_1104.jpg"));
        assert!(!name_matches("*계약*", "견적서.pdf"));
        assert!(!name_matches("*.pdf", "a.pdf.exe"));
        assert!(name_matches("*", ""));
    }
}
