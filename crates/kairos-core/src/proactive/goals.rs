//! Goals: what the owner is working toward, for this week or for good, in his words
//! (`goals.json` in the data directory), with their change history.
//!
//! The plan reviews and the day's plan propose next steps toward the active goals; without one,
//! initiative stays silent. A goal is persistent state that later runs trust: the model sets one
//! through the approval policy (`agent/tools.rs`), and every change is written to the history
//! with its origin.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use super::{Origin, StoreError, journal::Journal, one_line, read_json, with_lock, write_json};

pub const FILE: &str = "goals.json";
/// Most goals kept active at a time.
pub const MAX_ACTIVE: usize = 10;
pub const MAX_TEXT_CHARS: usize = 300;

/// How long a goal is meant to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Horizon {
    /// This week: it ends on the Sunday of the week it was set.
    Week,
    /// Until he closes it.
    Ongoing,
}

impl Horizon {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "week" => Some(Self::Week),
            "ongoing" => Some(Self::Ongoing),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Ongoing => "ongoing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    Active,
    /// Reached.
    Done,
    /// Given up.
    Dropped,
    /// Taken back right after it was set ([취소]).
    Cancelled,
    /// A week goal whose week passed.
    Ended,
}

impl GoalState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Done => "done",
            Self::Dropped => "dropped",
            Self::Cancelled => "cancelled",
            Self::Ended => "ended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub id: u64,
    /// The goal in his words.
    pub text: String,
    pub horizon: Horizon,
    /// A week goal's last local day, `YYYY-MM-DD`.
    #[serde(default)]
    pub until: Option<String>,
    pub state: GoalState,
    pub created_at: String,
    pub updated_at: String,
    /// How it was set: `said` (in a clean session), `approved` (on a card) or `owner` (on a
    /// screen).
    #[serde(default)]
    pub source: String,
    /// The session or job that set it.
    #[serde(default)]
    pub task: Option<String>,
}

impl Goal {
    /// `G-3`.
    pub fn label(&self) -> String {
        format!("G-{}", self.id)
    }

    pub fn is_active(&self) -> bool {
        self.state == GoalState::Active
    }

    /// Whether a week goal's week is over on `today`.
    pub fn past(&self, today: NaiveDate) -> bool {
        self.until
            .as_deref()
            .and_then(|until| NaiveDate::parse_from_str(until, "%Y-%m-%d").ok())
            .is_some_and(|until| today > until)
    }

    /// One English line for the model: `G-2 (this week, until 2026-11-29): "…"`.
    pub fn describe(&self) -> String {
        let span = match (self.horizon, &self.until) {
            (Horizon::Week, Some(until)) => format!("this week, until {until}"),
            (Horizon::Week, None) => "this week".to_owned(),
            (Horizon::Ongoing, _) => "ongoing".to_owned(),
        };
        format!("{} ({span}): \"{}\"", self.label(), self.text)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    items: Vec<Goal>,
}

#[derive(Debug, Clone)]
pub struct GoalStore {
    path: PathBuf,
    journal: Journal,
}

/// The Sunday that ends the week of `day`.
pub fn week_end(day: NaiveDate) -> NaiveDate {
    let left = 6 - i64::from(day.weekday().num_days_from_monday());
    day + Duration::days(left)
}

fn clean_text(text: &str) -> Result<String, StoreError> {
    let text = one_line(text, MAX_TEXT_CHARS + 1);
    if text.is_empty() {
        return Err(StoreError::Invalid("the goal must not be empty".to_owned()));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(StoreError::Invalid(format!("a goal is at most {MAX_TEXT_CHARS} characters")));
    }
    Ok(text)
}

impl GoalStore {
    pub fn new(root: &Path) -> Self {
        Self { path: root.join(FILE), journal: Journal::new(root, "goals") }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Every goal, oldest first.
    pub fn list(&self) -> Vec<Goal> {
        with_lock(&self.path, || read_json::<Stored>(&self.path).items)
    }

    pub fn active(&self) -> Vec<Goal> {
        self.list().into_iter().filter(Goal::is_active).collect()
    }

    pub fn get(&self, id: u64) -> Option<Goal> {
        self.list().into_iter().find(|goal| goal.id == id)
    }

    fn modify<T>(
        &self,
        change: impl FnOnce(&mut Vec<Goal>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        with_lock(&self.path, || {
            let mut stored = read_json::<Stored>(&self.path);
            let out = change(&mut stored.items)?;
            write_json(&self.path, &stored)?;
            Ok(out)
        })
    }

    /// Sets a goal. The same goal, still active, is returned instead of a second one.
    pub fn add(
        &self,
        text: &str,
        horizon: Horizon,
        source: &str,
        origin: &Origin,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Goal, StoreError> {
        let text = clean_text(text)?;
        let today = now.with_timezone(tz).date_naive();
        let (made, new) = self.modify(|items| {
            if let Some(same) = items.iter().find(|g| g.is_active() && g.text == text) {
                return Ok((same.clone(), false));
            }
            if items.iter().filter(|g| g.is_active()).count() >= MAX_ACTIVE {
                return Err(StoreError::Limit(format!(
                    "at most {MAX_ACTIVE} goals at a time; close one first"
                )));
            }
            let id = items.iter().map(|g| g.id).max().unwrap_or(0) + 1;
            let stamp = now.to_rfc3339();
            let goal = Goal {
                id,
                text,
                horizon,
                until: (horizon == Horizon::Week)
                    .then(|| week_end(today).format("%Y-%m-%d").to_string()),
                state: GoalState::Active,
                created_at: stamp.clone(),
                updated_at: stamp,
                source: source.to_owned(),
                task: origin.task.clone(),
            };
            items.push(goal.clone());
            Ok((goal, true))
        })?;
        if new {
            self.journal.record(origin, "add", &made.label(), None::<&Goal>, Some(&made));
        }
        Ok(made)
    }

    /// Rewords an active goal or changes its horizon.
    pub fn update(
        &self,
        id: u64,
        text: Option<&str>,
        horizon: Option<Horizon>,
        origin: &Origin,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Goal, StoreError> {
        let text = text.map(clean_text).transpose()?;
        let today = now.with_timezone(tz).date_naive();
        let (before, after) = self.modify(|items| {
            let goal = items.iter_mut().find(|g| g.id == id).ok_or(StoreError::NotFound)?;
            if !goal.is_active() {
                return Err(StoreError::Invalid("this goal is no longer active".to_owned()));
            }
            let before = goal.clone();
            if let Some(text) = text {
                goal.text = text;
            }
            if let Some(horizon) = horizon
                && horizon != goal.horizon
            {
                goal.horizon = horizon;
                goal.until = (horizon == Horizon::Week)
                    .then(|| week_end(today).format("%Y-%m-%d").to_string());
            }
            goal.updated_at = now.to_rfc3339();
            Ok((before, goal.clone()))
        })?;
        self.journal.record(origin, "update", &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Closes an active goal: reached, given up, or taken back.
    pub fn close(
        &self,
        id: u64,
        state: GoalState,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Goal, StoreError> {
        if state == GoalState::Active {
            return Err(StoreError::Invalid("closing needs an end state".to_owned()));
        }
        let (before, after) = self.modify(|items| {
            let goal = items.iter_mut().find(|g| g.id == id).ok_or(StoreError::NotFound)?;
            if !goal.is_active() {
                return Err(StoreError::Invalid("this goal is no longer active".to_owned()));
            }
            let before = goal.clone();
            goal.state = state;
            goal.updated_at = now.to_rfc3339();
            Ok((before, goal.clone()))
        })?;
        self.journal.record(origin, state.as_str(), &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// Ends the week goals whose week is over on `now`'s local day. Returns them.
    pub fn end_past(&self, now: DateTime<Utc>, tz: &Tz) -> Vec<Goal> {
        let today = now.with_timezone(tz).date_naive();
        if !self.active().iter().any(|goal| goal.past(today)) {
            return Vec::new();
        }
        let ended = self.modify(|items| {
            let mut ended = Vec::new();
            for goal in items.iter_mut().filter(|g| g.is_active() && g.past(today)) {
                let before = goal.clone();
                goal.state = GoalState::Ended;
                goal.updated_at = now.to_rfc3339();
                ended.push((before, goal.clone()));
            }
            Ok(ended)
        });
        let ended = ended.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot end the past week goals");
            Vec::new()
        });
        for (before, after) in &ended {
            self.journal.record(
                &Origin::system(),
                "ended",
                &after.label(),
                Some(before),
                Some(after),
            );
        }
        ended.into_iter().map(|(_, after)| after).collect()
    }
}

/// `G-3` or `3` as a goal's number.
pub fn parse_id(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.strip_prefix("G-").or_else(|| text.strip_prefix("g-")).unwrap_or(text);
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use chrono_tz::Asia::Seoul;

    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-25T14:32:10+09:00").expect("time").with_timezone(&Utc)
    }

    #[test]
    fn a_week_goal_ends_on_sunday_and_every_change_is_in_the_history() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GoalStore::new(dir.path());
        let goal = store
            .add(
                "한빛 견적 비교 끝내기",
                Horizon::Week,
                "said",
                &Origin::claude("desk"),
                now(),
                &Seoul,
            )
            .expect("set");
        assert_eq!((goal.label().as_str(), goal.until.as_deref()), ("G-1", Some("2026-11-29")));
        let again = store
            .add(
                "한빛 견적 비교 끝내기",
                Horizon::Week,
                "said",
                &Origin::claude("desk"),
                now(),
                &Seoul,
            )
            .expect("same");
        assert_eq!(again.id, 1, "the same goal twice is one record");
        let ongoing = store
            .add("세무 서류는 매달 정리", Horizon::Ongoing, "said", &Origin::user(), now(), &Seoul)
            .expect("set");
        assert_eq!(ongoing.until, None);
        let moved = store
            .update(
                1,
                Some("한빛·대성 견적 비교 끝내기"),
                None,
                &Origin::claude("desk"),
                now(),
                &Seoul,
            )
            .expect("updated");
        assert_eq!(moved.text, "한빛·대성 견적 비교 끝내기");
        store.close(2, GoalState::Done, &Origin::user(), now()).expect("closed");
        assert!(store.close(2, GoalState::Dropped, &Origin::user(), now()).is_err());
        assert_eq!(store.active().len(), 1);
        // Monday next week: the week goal is over.
        let monday = now() + Duration::days(5);
        let ended = store.end_past(monday, &Seoul);
        assert_eq!(ended.len(), 1);
        assert!(store.active().is_empty());
        let actions: Vec<String> = store
            .journal()
            .read(10)
            .iter()
            .filter_map(|e| e["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(actions, ["add", "add", "update", "done", "ended"]);
        assert_eq!(store.journal().read(10)[0]["origin"], "claude");
        assert!(store.add(" ", Horizon::Week, "said", &Origin::user(), now(), &Seoul).is_err());
        assert_eq!(parse_id("G-12"), Some(12));
        assert_eq!(parse_id("3"), Some(3));
    }

    #[test]
    fn a_missing_or_old_file_loads() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(GoalStore::new(dir.path()).list().is_empty());
        let old = r#"{"items":[{"id":4,"text":"보고서","horizon":"ongoing","state":"active",
            "created_at":"2026-11-20T09:00:00Z","updated_at":"2026-11-20T09:00:00Z"}]}"#;
        std::fs::write(dir.path().join(FILE), old).expect("write");
        let goals = GoalStore::new(dir.path()).active();
        assert_eq!((goals[0].id, goals[0].source.as_str()), (4, ""));
    }
}
