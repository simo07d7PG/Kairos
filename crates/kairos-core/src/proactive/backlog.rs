//! The backlog (할 일): things to do, suggested by the user, Claude, the
//! heartbeat or a watcher. Stored in `backlog.json`.
//!
//! Suggestions are inert until the user acts on them. The file also keeps a
//! short memory of what the user dismissed or accepted, so the same idea is
//! not proposed again.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{
    Origin, StoreError, block, journal::Journal, new_id, one_line, read_json, with_lock, write_json,
};

pub const FILE: &str = "backlog.json";
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_DETAIL_CHARS: usize = 1000;
/// Items kept in total; finished and dismissed ones are dropped first.
pub const MAX_ITEMS: usize = 300;
/// Open (not done, not dismissed) items allowed.
pub const MAX_OPEN: usize = 150;
/// Suggestions waiting for the user's decision.
pub const MAX_SUGGESTED: usize = 30;
/// What the user decided is remembered for this many items.
const MAX_DECISIONS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    User,
    Claude,
    Heartbeat,
    Watcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Something to do.
    #[default]
    Task,
    /// A question for the user.
    Question,
    /// Something the user may want to know.
    Note,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 제안: waits for the user.
    Suggested,
    /// 할 일
    Todo,
    /// 진행 중
    InProgress,
    /// 완료
    Done,
    /// 무시
    Dismissed,
}

impl Status {
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Dismissed)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub source: Source,
    #[serde(default)]
    pub kind: Kind,
    pub status: Status,
    /// The conversation it came from or was started in.
    #[serde(default)]
    pub task_id: Option<String>,
    /// The user's answer to a question.
    #[serde(default)]
    pub answer: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// What the user decided about a suggestion, kept after the item itself is gone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub title: String,
    /// `dismissed` or `accepted`.
    pub outcome: String,
    pub at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    items: Vec<Item>,
    #[serde(default)]
    decisions: Vec<Decision>,
}

/// An item to add.
#[derive(Debug, Clone)]
pub struct NewItem {
    pub title: String,
    pub detail: String,
    pub source: Source,
    pub kind: Kind,
    pub status: Status,
    pub task_id: Option<String>,
}

impl NewItem {
    /// An item the user typed: straight onto the list.
    pub fn user(title: &str, detail: &str) -> Self {
        Self {
            title: title.to_owned(),
            detail: detail.to_owned(),
            source: Source::User,
            kind: Kind::Task,
            status: Status::Todo,
            task_id: None,
        }
    }

    /// A suggestion from someone else: it waits for the user.
    pub fn suggestion(source: Source, title: &str, detail: &str) -> Self {
        Self {
            title: title.to_owned(),
            detail: detail.to_owned(),
            source,
            kind: Kind::Task,
            status: Status::Suggested,
            task_id: None,
        }
    }
}

/// Changes to an item. Absent fields stay as they are.
#[derive(Debug, Clone, Default)]
pub struct ItemPatch {
    pub title: Option<String>,
    pub detail: Option<String>,
    pub status: Option<Status>,
    /// An empty id unlinks.
    pub task_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BacklogStore {
    path: PathBuf,
    journal: Journal,
}

/// How alike two titles are, 0 to 1 (Dice coefficient over letter pairs, ignoring case,
/// spaces and punctuation).
pub fn similarity(a: &str, b: &str) -> f64 {
    fn pairs(text: &str) -> Vec<(char, char)> {
        let letters: Vec<char> =
            text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
        if letters.len() == 1 {
            return vec![(letters[0], ' ')];
        }
        letters.windows(2).map(|w| (w[0], w[1])).collect()
    }
    let (mut left, right) = (pairs(a), pairs(b));
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let total = (left.len() + right.len()) as f64;
    let mut shared = 0usize;
    for pair in right {
        if let Some(at) = left.iter().position(|p| *p == pair) {
            left.swap_remove(at);
            shared += 1;
        }
    }
    2.0 * shared as f64 / total
}

/// Titles at least this alike count as the same idea.
pub const SAME_IDEA: f64 = 0.8;

impl BacklogStore {
    pub fn new(root: &Path) -> Self {
        Self { path: root.join(FILE), journal: Journal::new(root, "backlog") }
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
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

    pub fn list(&self) -> Vec<Item> {
        with_lock(&self.path, || read_json::<Stored>(&self.path).items)
    }

    pub fn get(&self, id: &str) -> Option<Item> {
        self.list().into_iter().find(|item| item.id == id)
    }

    /// Items waiting for the user's decision (the sidebar badge).
    pub fn suggested_count(&self) -> usize {
        self.list().iter().filter(|item| item.status == Status::Suggested).count()
    }

    /// The user's recent decisions, newest first.
    pub fn decisions(&self, limit: usize) -> Vec<Decision> {
        with_lock(&self.path, || {
            read_json::<Stored>(&self.path).decisions.into_iter().rev().take(limit).collect()
        })
    }

    /// Whether `title` repeats an open item, a dismissed or accepted one, or a decision.
    pub fn knows(&self, title: &str) -> bool {
        let stored = with_lock(&self.path, || read_json::<Stored>(&self.path));
        stored.items.iter().any(|item| similarity(&item.title, title) >= SAME_IDEA)
            || stored.decisions.iter().any(|d| similarity(&d.title, title) >= SAME_IDEA)
    }

    pub fn add(
        &self,
        new: NewItem,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Item, StoreError> {
        let title = one_line(&new.title, MAX_TITLE_CHARS);
        if title.is_empty() {
            return Err(StoreError::Invalid("the title must not be empty".to_owned()));
        }
        let detail = block(&new.detail, MAX_DETAIL_CHARS);
        let item = self.modify(|stored| {
            let open = stored.items.iter().filter(|i| i.status.is_open()).count();
            if open >= MAX_OPEN {
                return Err(StoreError::Limit(format!(
                    "the list already has {MAX_OPEN} open items"
                )));
            }
            if new.status == Status::Suggested {
                let waiting = stored.items.iter().filter(|i| i.status == Status::Suggested).count();
                if waiting >= MAX_SUGGESTED {
                    return Err(StoreError::Limit(format!(
                        "{MAX_SUGGESTED} suggestions are already waiting for the user"
                    )));
                }
            }
            let stamp = now.to_rfc3339();
            let item = Item {
                id: new_id("b", now, |id| stored.items.iter().any(|i| i.id == id)),
                title,
                detail,
                source: new.source,
                kind: new.kind,
                status: new.status,
                task_id: new.task_id,
                answer: None,
                created_at: stamp.clone(),
                updated_at: stamp,
            };
            stored.items.push(item.clone());
            // Over the total cap: drop the oldest finished or dismissed items.
            while stored.items.len() > MAX_ITEMS {
                match stored.items.iter().position(|i| !i.status.is_open()) {
                    Some(at) => {
                        stored.items.remove(at);
                    }
                    None => break,
                }
            }
            Ok(item)
        })?;
        self.journal.record(origin, "add", &item.id, None::<&Item>, Some(&item));
        Ok(item)
    }

    pub fn update(
        &self,
        id: &str,
        patch: ItemPatch,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Item, StoreError> {
        let (before, after) = self.modify(|stored| {
            let at = stored.items.iter().position(|i| i.id == id).ok_or(StoreError::NotFound)?;
            let before = stored.items[at].clone();
            let mut next = before.clone();
            if let Some(title) = &patch.title {
                let title = one_line(title, MAX_TITLE_CHARS);
                if title.is_empty() {
                    return Err(StoreError::Invalid("the title must not be empty".to_owned()));
                }
                next.title = title;
            }
            if let Some(detail) = &patch.detail {
                next.detail = block(detail, MAX_DETAIL_CHARS);
            }
            if let Some(task) = &patch.task_id {
                next.task_id = Some(task.clone()).filter(|t| !t.is_empty());
            }
            if let Some(status) = patch.status
                && status != next.status
            {
                // Only suggestions the user rules on are remembered.
                let outcome = match (next.status, status) {
                    (_, Status::Dismissed) => Some("dismissed"),
                    (Status::Suggested, Status::Todo | Status::InProgress | Status::Done) => {
                        Some("accepted")
                    }
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    stored.decisions.push(Decision {
                        title: next.title.clone(),
                        outcome: outcome.to_owned(),
                        at: now.to_rfc3339(),
                    });
                    let extra = stored.decisions.len().saturating_sub(MAX_DECISIONS);
                    stored.decisions.drain(..extra);
                }
                next.status = status;
            }
            next.updated_at = now.to_rfc3339();
            stored.items[at] = next.clone();
            Ok((before, next))
        })?;
        self.journal.record(origin, "update", id, Some(&before), Some(&after));
        Ok(after)
    }

    /// Stores the user's answer to a question and closes it.
    pub fn answer(&self, id: &str, text: &str, now: DateTime<Utc>) -> Result<Item, StoreError> {
        let text = block(text, MAX_DETAIL_CHARS);
        if text.is_empty() {
            return Err(StoreError::Invalid("the answer must not be empty".to_owned()));
        }
        let after = self.modify(|stored| {
            let item = stored.items.iter_mut().find(|i| i.id == id).ok_or(StoreError::NotFound)?;
            if item.kind != Kind::Question {
                return Err(StoreError::Invalid("only questions can be answered".to_owned()));
            }
            item.answer = Some(text);
            item.status = Status::Done;
            item.updated_at = now.to_rfc3339();
            let kept = item.clone();
            stored.decisions.push(Decision {
                title: kept.title.clone(),
                outcome: "accepted".to_owned(),
                at: now.to_rfc3339(),
            });
            Ok(kept)
        })?;
        self.journal.record(&Origin::user(), "answer", id, None::<&Item>, Some(&after));
        Ok(after)
    }

    pub fn delete(&self, id: &str, origin: &Origin) -> Result<(), StoreError> {
        let before = self.modify(|stored| {
            let at = stored.items.iter().position(|i| i.id == id).ok_or(StoreError::NotFound)?;
            Ok(stored.items.remove(at))
        })?;
        self.journal.record(origin, "delete", id, Some(&before), None::<&Item>);
        Ok(())
    }

    /// Puts an item just before `before`, or last when `before` is `None`.
    pub fn move_before(&self, id: &str, before: Option<&str>) -> Result<(), StoreError> {
        self.modify(|stored| {
            let at = stored.items.iter().position(|i| i.id == id).ok_or(StoreError::NotFound)?;
            let item = stored.items.remove(at);
            let target = match before {
                Some(other) => stored
                    .items
                    .iter()
                    .position(|i| i.id == other)
                    .ok_or(StoreError::NotFound)
                    .inspect_err(|_| stored.items.insert(at, item.clone()))?,
                None => stored.items.len(),
            };
            stored.items.insert(target, item);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn store() -> (tempfile::TempDir, BacklogStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = BacklogStore::new(dir.path());
        (dir, store)
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-24T00:00:00Z").expect("time").with_timezone(&Utc)
    }

    #[test]
    fn crud_and_order() {
        let (_dir, store) = store();
        let a = store.add(NewItem::user("A", ""), &Origin::user(), now()).expect("a");
        let b = store.add(NewItem::user("B", "detail"), &Origin::user(), now()).expect("b");
        let c = store.add(NewItem::user("C", ""), &Origin::user(), now()).expect("c");
        assert_eq!(a.status, Status::Todo);
        let titles = |s: &BacklogStore| s.list().into_iter().map(|i| i.title).collect::<Vec<_>>();
        assert_eq!(titles(&store), ["A", "B", "C"]);
        store.move_before(&c.id, Some(&a.id)).expect("moved");
        assert_eq!(titles(&store), ["C", "A", "B"]);
        store.move_before(&c.id, None).expect("to the end");
        assert_eq!(titles(&store), ["A", "B", "C"]);
        assert_eq!(store.move_before(&c.id, Some("nope")), Err(StoreError::NotFound));
        assert_eq!(titles(&store), ["A", "B", "C"], "a failed move changes nothing");

        let patch = ItemPatch { title: Some("B2".into()), ..Default::default() };
        let changed = store.update(&b.id, patch, &Origin::user(), now()).expect("updated");
        assert_eq!(changed.title, "B2");
        assert_eq!(changed.detail, "detail");
        let empty = ItemPatch { title: Some("  ".into()), ..Default::default() };
        assert!(store.update(&b.id, empty, &Origin::user(), now()).is_err());
        store.delete(&a.id, &Origin::user()).expect("deleted");
        assert_eq!(titles(&store), ["B2", "C"]);
        assert_eq!(store.delete(&a.id, &Origin::user()), Err(StoreError::NotFound));
        assert_eq!(store.journal().read(50).len(), 3 + 1 + 1);
    }

    #[test]
    fn text_is_cleaned_and_capped() {
        let (_dir, store) = store();
        let long = "가".repeat(500);
        let item = store
            .add(
                NewItem::suggestion(
                    Source::Claude,
                    &format!("  Do\tthis\n{long}"),
                    &"x".repeat(5000),
                ),
                &Origin::claude("t"),
                now(),
            )
            .expect("added");
        assert_eq!(item.title.chars().count(), MAX_TITLE_CHARS);
        assert!(!item.title.contains('\n'));
        assert_eq!(item.detail.chars().count(), MAX_DETAIL_CHARS);
        assert_eq!(item.status, Status::Suggested);
        assert!(store.add(NewItem::user("  ", ""), &Origin::user(), now()).is_err());
    }

    #[test]
    fn caps_on_suggestions_and_open_items() {
        let (_dir, store) = store();
        for n in 0..MAX_SUGGESTED {
            let title = format!("suggestion number {n} {}", "z".repeat(n));
            store
                .add(
                    NewItem::suggestion(Source::Heartbeat, &title, ""),
                    &Origin::heartbeat(),
                    now(),
                )
                .expect("fits");
        }
        let over = store.add(
            NewItem::suggestion(Source::Heartbeat, "one more", ""),
            &Origin::heartbeat(),
            now(),
        );
        assert!(matches!(over, Err(StoreError::Limit(_))));
        // The user can still add their own items.
        store.add(NewItem::user("mine", ""), &Origin::user(), now()).expect("fits");
        assert_eq!(store.suggested_count(), MAX_SUGGESTED);
    }

    #[test]
    fn finished_items_are_dropped_first_when_full() {
        let (_dir, store) = store();
        let first =
            store.add(NewItem::user("done long ago", ""), &Origin::user(), now()).expect("a");
        store
            .update(
                &first.id,
                ItemPatch { status: Some(Status::Done), ..Default::default() },
                &Origin::user(),
                now(),
            )
            .expect("done");
        for n in 0..MAX_ITEMS {
            let status = if n % 2 == 0 { Status::Dismissed } else { Status::Done };
            let item = store
                .add(NewItem::user(&format!("item {n}"), ""), &Origin::user(), now())
                .expect("fits");
            store
                .update(
                    &item.id,
                    ItemPatch { status: Some(status), ..Default::default() },
                    &Origin::user(),
                    now(),
                )
                .expect("closed");
        }
        let items = store.list();
        assert_eq!(items.len(), MAX_ITEMS);
        assert!(items.iter().all(|i| i.title != "done long ago"));
    }

    #[test]
    fn dismissed_and_accepted_suggestions_are_remembered() {
        let (_dir, store) = store();
        let a = store
            .add(
                NewItem::suggestion(Source::Heartbeat, "Clean up the Downloads folder", ""),
                &Origin::heartbeat(),
                now(),
            )
            .expect("a");
        let b = store
            .add(
                NewItem::suggestion(Source::Heartbeat, "Back up the photos", ""),
                &Origin::heartbeat(),
                now(),
            )
            .expect("b");
        store
            .update(
                &a.id,
                ItemPatch { status: Some(Status::Dismissed), ..Default::default() },
                &Origin::user(),
                now() + Duration::hours(1),
            )
            .expect("dismissed");
        store
            .update(
                &b.id,
                ItemPatch { status: Some(Status::Todo), ..Default::default() },
                &Origin::user(),
                now() + Duration::hours(2),
            )
            .expect("accepted");
        let decisions = store.decisions(10);
        assert_eq!(decisions[0].outcome, "accepted");
        assert_eq!(decisions[1].outcome, "dismissed");
        // Even after the items are deleted, the same idea is known.
        store.delete(&a.id, &Origin::user()).expect("deleted");
        assert!(store.knows("clean up the downloads folder!"));
        assert!(store.knows("Clean up Downloads folder"));
        assert!(store.knows("Back up the photos"));
        assert!(!store.knows("Renew the passport"));
        // Moving a todo to in progress is not a new decision.
        store
            .update(
                &b.id,
                ItemPatch { status: Some(Status::InProgress), ..Default::default() },
                &Origin::user(),
                now(),
            )
            .expect("started");
        assert_eq!(store.decisions(10).len(), 2);
    }

    #[test]
    fn questions_are_answered_once() {
        let (_dir, store) = store();
        let mut new =
            NewItem::suggestion(Source::Heartbeat, "Which folder holds the receipts?", "");
        new.kind = Kind::Question;
        let question = store.add(new, &Origin::heartbeat(), now()).expect("added");
        let task = store.add(NewItem::user("a task", ""), &Origin::user(), now()).expect("task");
        assert!(store.answer(&task.id, "x", now()).is_err(), "only questions take answers");
        assert!(store.answer(&question.id, "  ", now()).is_err());
        let answered = store.answer(&question.id, "D:\\Receipts", now()).expect("answered");
        assert_eq!(answered.status, Status::Done);
        assert_eq!(answered.answer.as_deref(), Some("D:\\Receipts"));
        assert_eq!(store.suggested_count(), 0);
    }

    #[test]
    fn similarity_is_forgiving_about_form_but_not_meaning() {
        assert!(similarity("Fix the build", "fix the build.") >= SAME_IDEA);
        assert!(similarity("영수증 폴더 정리", "영수증 폴더 정리하기") >= SAME_IDEA);
        assert!(similarity("Fix the build", "Write the report") < SAME_IDEA);
        assert_eq!(similarity("", "abc"), 0.0);
    }

    #[test]
    fn old_files_load() {
        let (dir, store) = store();
        let old = r#"{"items":[{"id":"b1","title":"t","source":"user","status":"todo","created_at":"x","updated_at":"x"}]}"#;
        std::fs::write(dir.path().join(FILE), old).expect("write");
        let items = store.list();
        assert_eq!(items[0].kind, Kind::Task);
        assert_eq!(items[0].detail, "");
    }
}
