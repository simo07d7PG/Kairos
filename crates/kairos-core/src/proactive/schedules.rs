//! Stored schedules: a prompt, optional folder and options, and a time rule.
//!
//! Stored in `schedules.json` in the data directory. The file also holds what
//! the scheduler needs to survive a restart without firing twice: the
//! `anchor_at` moment up to which occurrences are done.

use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use super::{
    Origin, StoreError, block,
    journal::Journal,
    new_id, one_line, read_json,
    schedule::{Due, Rule, RuleError, Timing, due},
    with_lock, write_json,
};

pub const FILE: &str = "schedules.json";
pub const MAX_SCHEDULES: usize = 50;
pub const MAX_NAME_CHARS: usize = 60;
pub const MAX_PROMPT_CHARS: usize = 20_000;
const MAX_FOLDER_CHARS: usize = 500;

/// Choices for the conversations a schedule starts. Absent fields follow the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub web: Option<bool>,
    pub desktop: Option<bool>,
    pub memory: Option<bool>,
    pub skills: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub options: RunOptions,
    pub rule: Rule,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Run once at the next start when firings were missed.
    #[serde(default = "yes")]
    pub catch_up: bool,
    /// The morning briefing: its prompt gets a digest appended when it fires.
    #[serde(default)]
    pub briefing: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Occurrences up to this moment are done (RFC 3339).
    pub anchor_at: String,
    /// A firing is waiting for room to start.
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub last_fired_at: Option<String>,
    #[serde(default)]
    pub last_task_id: Option<String>,
    /// Why the last firing did not start a conversation, if it did not.
    #[serde(default)]
    pub last_error: Option<String>,
    /// A firing was skipped because the app was off and `catch_up` is off.
    #[serde(default)]
    pub last_skipped_at: Option<String>,
}

fn yes() -> bool {
    true
}

impl Schedule {
    pub fn anchor(&self) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&self.anchor_at)
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
    }

    /// What the scheduler should do with this schedule at `now`.
    pub fn due<Tz: TimeZone>(&self, now: DateTime<Utc>, tz: &Tz) -> Result<Due, RuleError> {
        due(
            &Timing {
                rule: &self.rule,
                enabled: self.enabled,
                catch_up: self.catch_up,
                anchor: self.anchor(),
                pending: self.pending,
            },
            now,
            tz,
        )
    }

    /// The next time it will fire, if it is on and has one.
    pub fn next_run<Tz: TimeZone>(&self, tz: &Tz) -> Option<DateTime<Utc>> {
        if !self.enabled {
            return None;
        }
        self.rule.next_after(self.anchor(), tz).ok().flatten()
    }
}

/// What the user or Claude gives to create a schedule.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleSpec {
    pub name: String,
    pub prompt: String,
    pub project_id: Option<String>,
    pub workdir: Option<String>,
    pub options: RunOptions,
    pub rule: Rule,
    pub enabled: bool,
    pub catch_up: bool,
    pub briefing: bool,
}

impl ScheduleSpec {
    pub fn new(name: &str, prompt: &str, rule: Rule) -> Self {
        Self {
            name: name.to_owned(),
            prompt: prompt.to_owned(),
            project_id: None,
            workdir: None,
            options: RunOptions::default(),
            rule,
            enabled: true,
            catch_up: true,
            briefing: false,
        }
    }
}

/// Changes to a schedule. Absent fields stay as they are; an empty `workdir`
/// or `project_id` clears it.
#[derive(Debug, Clone, Default)]
pub struct SchedulePatch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub project_id: Option<String>,
    pub workdir: Option<String>,
    pub options: Option<RunOptions>,
    pub rule: Option<Rule>,
    pub enabled: Option<bool>,
    pub catch_up: Option<bool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    items: Vec<Schedule>,
}

#[derive(Debug, Clone)]
pub struct ScheduleStore {
    path: PathBuf,
    journal: Journal,
}

fn rule_error(error: &RuleError) -> StoreError {
    StoreError::Invalid(error.to_string())
}

fn clean_name(name: &str, prompt: &str) -> String {
    let name = one_line(name, MAX_NAME_CHARS);
    if name.is_empty() { one_line(prompt, 40) } else { name }
}

fn clean_folder(folder: Option<&str>) -> Result<Option<String>, StoreError> {
    match folder.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) if f.chars().count() > MAX_FOLDER_CHARS => {
            Err(StoreError::Invalid("folder path is too long".to_owned()))
        }
        other => Ok(other.map(str::to_owned)),
    }
}

fn clean_prompt(prompt: &str) -> Result<String, StoreError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(StoreError::Invalid("the prompt must not be empty".to_owned()));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(StoreError::Invalid(format!(
            "the prompt is over {MAX_PROMPT_CHARS} characters"
        )));
    }
    Ok(block(prompt, MAX_PROMPT_CHARS))
}

impl ScheduleStore {
    pub fn new(root: &Path) -> Self {
        Self { path: root.join(FILE), journal: Journal::new(root, "schedules") }
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn list(&self) -> Vec<Schedule> {
        with_lock(&self.path, || read_json::<Stored>(&self.path).items)
    }

    pub fn get(&self, id: &str) -> Option<Schedule> {
        self.list().into_iter().find(|s| s.id == id)
    }

    /// Reads, changes and writes the file under its lock.
    fn modify<T>(
        &self,
        change: impl FnOnce(&mut Vec<Schedule>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        with_lock(&self.path, || {
            let mut stored = read_json::<Stored>(&self.path);
            let out = change(&mut stored.items)?;
            write_json(&self.path, &stored)?;
            Ok(out)
        })
    }

    pub fn create<Tz: TimeZone>(
        &self,
        spec: ScheduleSpec,
        origin: &Origin,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Schedule, StoreError> {
        spec.rule.check(now, tz).map_err(|e| rule_error(&e))?;
        let prompt = clean_prompt(&spec.prompt)?;
        let workdir = clean_folder(spec.workdir.as_deref())?;
        let created = self.modify(|items| {
            if items.len() >= MAX_SCHEDULES {
                return Err(StoreError::Limit(format!("at most {MAX_SCHEDULES} schedules")));
            }
            let id = new_id("s", now, |id| items.iter().any(|s| s.id == id));
            let stamp = now.to_rfc3339();
            let schedule = Schedule {
                id,
                name: clean_name(&spec.name, &prompt),
                prompt,
                project_id: spec.project_id.filter(|p| !p.is_empty()),
                workdir,
                options: spec.options,
                rule: spec.rule.with_anchor(now),
                enabled: spec.enabled,
                catch_up: spec.catch_up,
                briefing: spec.briefing,
                created_at: stamp.clone(),
                updated_at: stamp.clone(),
                anchor_at: stamp,
                pending: false,
                last_fired_at: None,
                last_task_id: None,
                last_error: None,
                last_skipped_at: None,
            };
            items.push(schedule.clone());
            Ok(schedule)
        })?;
        self.journal.record(origin, "create", &created.id, None::<&Schedule>, Some(&created));
        Ok(created)
    }

    pub fn update<Tz: TimeZone>(
        &self,
        id: &str,
        patch: SchedulePatch,
        origin: &Origin,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Schedule, StoreError> {
        let (before, after) = self.modify(|items| {
            let schedule = items.iter_mut().find(|s| s.id == id).ok_or(StoreError::NotFound)?;
            let before = schedule.clone();
            let mut next = schedule.clone();
            if let Some(prompt) = &patch.prompt {
                next.prompt = clean_prompt(prompt)?;
            }
            if let Some(name) = &patch.name {
                next.name = clean_name(name, &next.prompt);
            }
            if let Some(project) = &patch.project_id {
                next.project_id = Some(project.clone()).filter(|p| !p.is_empty());
            }
            if patch.workdir.is_some() {
                next.workdir = clean_folder(patch.workdir.as_deref())?;
            }
            if let Some(options) = &patch.options {
                next.options = options.clone();
            }
            if let Some(catch_up) = patch.catch_up {
                next.catch_up = catch_up;
            }
            let mut restart_clock = false;
            if let Some(rule) = &patch.rule
                && *rule != next.rule
            {
                rule.check(now, tz).map_err(|e| rule_error(&e))?;
                // A new rule starts counting now, so a change never causes an immediate run.
                next.rule = rule.clone().with_anchor(now);
                restart_clock = true;
            }
            if let Some(enabled) = patch.enabled
                && enabled != next.enabled
            {
                next.enabled = enabled;
                // Resuming counts from now: nothing that came due while paused is "missed".
                restart_clock |= enabled;
            }
            if restart_clock {
                next.anchor_at = now.to_rfc3339();
                next.pending = false;
            }
            if !next.enabled {
                next.pending = false;
            }
            next.updated_at = now.to_rfc3339();
            *schedule = next.clone();
            Ok((before, next))
        })?;
        self.journal.record(origin, "update", id, Some(&before), Some(&after));
        Ok(after)
    }

    pub fn delete(&self, id: &str, origin: &Origin) -> Result<(), StoreError> {
        let before = self.modify(|items| {
            let at = items.iter().position(|s| s.id == id).ok_or(StoreError::NotFound)?;
            Ok(items.remove(at))
        })?;
        self.journal.record(origin, "delete", id, Some(&before), None::<&Schedule>);
        Ok(())
    }

    /// Records that the occurrence at `at` is handled and, when a run started,
    /// which conversation it is. Done before the run starts, so a restart never
    /// fires the same occurrence twice.
    pub fn advance(
        &self,
        id: &str,
        at: DateTime<Utc>,
        skipped: bool,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.modify(|items| {
            let schedule = items.iter_mut().find(|s| s.id == id).ok_or(StoreError::NotFound)?;
            if at > schedule.anchor() {
                schedule.anchor_at = at.to_rfc3339();
            }
            schedule.pending = false;
            if skipped {
                schedule.last_skipped_at = Some(now.to_rfc3339());
            }
            Ok(())
        })
    }

    /// A firing could not start for lack of room; keep it waiting.
    pub fn mark_pending(&self, id: &str) -> Result<(), StoreError> {
        self.modify(|items| {
            let schedule = items.iter_mut().find(|s| s.id == id).ok_or(StoreError::NotFound)?;
            schedule.pending = true;
            Ok(())
        })
    }

    /// The result of trying to start a run: its conversation, or why not.
    pub fn record_run(
        &self,
        id: &str,
        now: DateTime<Utc>,
        result: Result<&str, &str>,
    ) -> Result<(), StoreError> {
        self.modify(|items| {
            let schedule = items.iter_mut().find(|s| s.id == id).ok_or(StoreError::NotFound)?;
            schedule.pending = false;
            schedule.last_fired_at = Some(now.to_rfc3339());
            match result {
                Ok(task) => {
                    schedule.last_task_id = Some(task.to_owned());
                    schedule.last_error = None;
                }
                Err(message) => schedule.last_error = Some(one_line(message, 300)),
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use chrono_tz::Asia::Seoul;

    use super::*;

    fn store() -> (tempfile::TempDir, ScheduleStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ScheduleStore::new(dir.path());
        (dir, store)
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-24T00:00:00Z").expect("time").with_timezone(&Utc)
    }

    fn daily() -> Rule {
        Rule::Daily { time: "09:00".to_owned() }
    }

    #[test]
    fn create_update_delete_with_history() {
        let (dir, store) = store();
        let made = store
            .create(
                ScheduleSpec::new(" Morning \n report ", "Summarize my day", daily()),
                &Origin::user(),
                now(),
                &Seoul,
            )
            .expect("created");
        assert_eq!(made.name, "Morning report");
        assert!(made.enabled && made.catch_up && !made.pending);
        assert_eq!(store.list().len(), 1);
        // A new store handle sees the same file.
        assert_eq!(ScheduleStore::new(dir.path()).get(&made.id), Some(made.clone()));

        let patch = SchedulePatch { name: Some("Evening".to_owned()), ..Default::default() };
        let changed =
            store.update(&made.id, patch, &Origin::user(), now(), &Seoul).expect("updated");
        assert_eq!(changed.name, "Evening");
        store.delete(&made.id, &Origin::claude("t1")).expect("deleted");
        assert!(store.list().is_empty());
        assert_eq!(store.delete(&made.id, &Origin::user()), Err(StoreError::NotFound));

        let history = store.journal().read(10);
        let actions: Vec<&str> = history.iter().filter_map(|e| e["action"].as_str()).collect();
        assert_eq!(actions, ["create", "update", "delete"]);
        assert_eq!(history[2]["origin"], "claude");
        assert_eq!(history[2]["task"], "t1");
        assert_eq!(history[1]["before"]["name"], "Morning report");
    }

    #[test]
    fn invalid_input_is_refused() {
        let (_dir, store) = store();
        let spec = |prompt: &str, rule: Rule| ScheduleSpec::new("x", prompt, rule);
        assert!(store.create(spec("  ", daily()), &Origin::user(), now(), &Seoul).is_err());
        assert!(
            store
                .create(
                    spec("p", Rule::Interval { minutes: 5, anchor: None }),
                    &Origin::user(),
                    now(),
                    &Seoul
                )
                .is_err()
        );
        assert!(
            store
                .create(
                    spec("p", Rule::Once { at: "2020-01-01T00:00".to_owned() }),
                    &Origin::user(),
                    now(),
                    &Seoul
                )
                .is_err()
        );
        assert!(store.list().is_empty());
        for _ in 0..MAX_SCHEDULES {
            store.create(spec("p", daily()), &Origin::user(), now(), &Seoul).expect("fits");
        }
        assert!(matches!(
            store.create(spec("p", daily()), &Origin::user(), now(), &Seoul),
            Err(StoreError::Limit(_))
        ));
    }

    #[test]
    fn firing_is_recorded_before_the_run_and_survives_a_restart() {
        let (dir, store) = store();
        let made = store
            .create(ScheduleSpec::new("n", "p", daily()), &Origin::user(), now(), &Seoul)
            .expect("created");
        // 2026-11-24T00:00Z is 09:00 in Seoul, so the next 09:00 is a day later.
        let fire_at = made.next_run(&Seoul).expect("next");
        let at = fire_at + Duration::seconds(5);
        assert_eq!(made.due(at, &Seoul), Ok(Due::Fire { at: fire_at, missed: false }));
        store.advance(&made.id, fire_at, false, at).expect("advance");
        store.record_run(&made.id, at, Ok("task-1")).expect("record");
        // A new process (a new handle) does not fire it again.
        let again = ScheduleStore::new(dir.path()).get(&made.id).expect("stored");
        assert_eq!(again.due(at + Duration::minutes(1), &Seoul), Ok(Due::Idle));
        assert_eq!(again.last_task_id.as_deref(), Some("task-1"));
        assert_eq!(again.next_run(&Seoul), Some(fire_at + Duration::days(1)));
    }

    #[test]
    fn pause_resume_and_edit_restart_the_clock() {
        let (_dir, store) = store();
        let made = store
            .create(ScheduleSpec::new("n", "p", daily()), &Origin::user(), now(), &Seoul)
            .expect("created");
        let pause = SchedulePatch { enabled: Some(false), ..Default::default() };
        let paused = store.update(&made.id, pause, &Origin::user(), now(), &Seoul).expect("paused");
        assert_eq!(paused.next_run(&Seoul), None);
        let later = now() + Duration::days(5);
        assert_eq!(paused.due(later, &Seoul), Ok(Due::Idle));
        // Resuming counts from the moment of resuming: the days paused are not "missed".
        let resume = SchedulePatch { enabled: Some(true), ..Default::default() };
        let resumed =
            store.update(&made.id, resume, &Origin::user(), later, &Seoul).expect("resumed");
        assert_eq!(resumed.due(later + Duration::minutes(1), &Seoul), Ok(Due::Idle));
        assert!(resumed.next_run(&Seoul).expect("next") > later);
        // A bad rule is refused and leaves the schedule as it was.
        let bad = SchedulePatch {
            rule: Some(Rule::Interval { minutes: 1, anchor: None }),
            ..Default::default()
        };
        assert!(store.update(&made.id, bad, &Origin::user(), later, &Seoul).is_err());
        assert_eq!(store.get(&made.id).expect("stored").rule, daily());
    }

    #[test]
    fn pending_waits_and_is_kept() {
        let (_dir, store) = store();
        let made = store
            .create(ScheduleSpec::new("n", "p", daily()), &Origin::user(), now(), &Seoul)
            .expect("created");
        let at = made.next_run(&Seoul).expect("next");
        store.advance(&made.id, at, false, at).expect("advance");
        store.mark_pending(&made.id).expect("pending");
        let waiting = store.get(&made.id).expect("stored");
        assert_eq!(waiting.due(at + Duration::hours(3), &Seoul), Ok(Due::Retry));
        store.record_run(&made.id, at, Err("no room\nleft")).expect("record");
        let done = store.get(&made.id).expect("stored");
        assert!(!done.pending);
        assert_eq!(done.last_error.as_deref(), Some("no room left"));
    }

    #[test]
    fn old_files_without_new_fields_load() {
        let (dir, store) = store();
        let old = r#"{"items":[{"id":"s1","name":"n","prompt":"p","rule":{"kind":"daily","time":"09:00"},
            "created_at":"2026-11-01T00:00:00Z","updated_at":"2026-11-01T00:00:00Z","anchor_at":"2026-11-01T00:00:00Z"}]}"#;
        std::fs::write(dir.path().join(FILE), old).expect("write");
        let loaded = store.list();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].enabled && loaded[0].catch_up && !loaded[0].briefing);
    }
}
