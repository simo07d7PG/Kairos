//! Suggestions: the next steps Kairos proposes on its own (`suggestions.json` in the data
//! directory), with their change history. The model proposes them with `propose` in a plan
//! review, in the day's plan or when he asks; the thread draws each batch as a card with
//! [하기] [나중에] [그만] per item. (The daily consolidation's profile-line proposals are a
//! different thing, in `proposals.json`.)
//!
//! What he answers shapes what comes next:
//! - **하기**: done with; the server starts the action as his own word.
//! - **나중에**: offered again at the next review at most once (the model repeats its title),
//!   then it lapses.
//! - **그만**: a suppression of that topic; later proposals of it are dropped, and the reviews
//!   tell the model.
//!
//! An item he never answers lapses after [`LAPSE_DAYS`]. A proposal that repeats an unanswered
//! one word for word (by title) is dropped, so nothing unanswered is said twice.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::{
    Origin, StoreError, block, journal::Journal, one_line, read_json, with_lock, write_json,
};

pub const FILE: &str = "suggestions.json";
/// Items one card may hold.
pub const MAX_ITEMS: usize = 3;
pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_WHY_CHARS: usize = 300;
pub const MAX_ACTION_CHARS: usize = 1000;
pub const MAX_TOPIC_CHARS: usize = 40;
/// An unanswered item lapses after this many days.
pub const LAPSE_DAYS: i64 = 3;
/// Items kept on disk; the oldest answered ones go first.
const MAX_KEPT: usize = 300;
const MAX_SUPPRESSIONS: usize = 100;

/// Why a card was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A scheduled plan review.
    Review,
    /// The day's plan, at his first presence.
    Today,
    /// He asked for ideas.
    Asked,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Today => "today",
            Self::Asked => "asked",
        }
    }

    /// Whether he did not ask for it: it counts toward the day's unsolicited messages.
    pub fn unsolicited(self) -> bool {
        self != Self::Asked
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Open,
    /// He pressed 하기.
    Doing,
    /// He pressed 나중에.
    Later,
    /// He pressed 그만.
    Stopped,
    /// Never answered, or put off and not offered again.
    Lapsed,
    /// Put off, then offered again on a later card.
    Again,
}

impl ItemState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Doing => "doing",
            Self::Later => "later",
            Self::Stopped => "stopped",
            Self::Lapsed => "lapsed",
            Self::Again => "again",
        }
    }
}

/// His answer to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Do,
    Later,
    Stop,
}

impl Answer {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "do" => Some(Self::Do),
            "later" => Some(Self::Later),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Do => "do",
            Self::Later => "later",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub id: u64,
    /// The card it is on.
    pub batch: u64,
    pub kind: Kind,
    /// What to do, in a few words (his language).
    pub title: String,
    /// Why now: the goal or fact it serves.
    pub why: String,
    /// What Kairos does when he presses 하기, as his own instruction.
    pub action: String,
    /// The kind of thing it is, for 그만.
    #[serde(default)]
    pub topic: String,
    pub state: ItemState,
    /// When it was proposed (RFC 3339).
    pub at: String,
    #[serde(default)]
    pub answered_at: Option<String>,
    /// The item put off earlier that this offers again.
    #[serde(default)]
    pub again_of: Option<u64>,
    /// Proposed in a session that had read outside content.
    #[serde(default)]
    pub outside: bool,
    /// The session that proposed it.
    #[serde(default)]
    pub task: Option<String>,
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.with_timezone(&Utc))
}

impl Suggestion {
    /// `S-7`.
    pub fn label(&self) -> String {
        format!("S-{}", self.id)
    }

    /// Whether he can still answer it at `now`.
    pub fn open_at(&self, now: DateTime<Utc>) -> bool {
        self.state == ItemState::Open
            && parse_time(&self.at).is_none_or(|at| now - at < Duration::days(LAPSE_DAYS))
    }
}

/// He said 그만 to a kind of proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suppression {
    pub topic: String,
    /// The item he said it to.
    pub title: String,
    pub item: u64,
    pub at: String,
}

/// An item as the model gives it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewSuggestion {
    pub title: String,
    pub why: String,
    pub action: String,
    pub topic: String,
}

/// What a proposal came to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Proposed {
    /// The card's number; `None` when every item was dropped.
    pub batch: Option<u64>,
    pub shown: Vec<Suggestion>,
    /// Items dropped, with why (English, for the model).
    pub dropped: Vec<(String, String)>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    next: u64,
    #[serde(default)]
    next_batch: u64,
    #[serde(default)]
    items: Vec<Suggestion>,
    #[serde(default)]
    suppressions: Vec<Suppression>,
}

#[derive(Debug, Clone)]
pub struct SuggestionStore {
    path: PathBuf,
    journal: Journal,
}

/// A title or topic compared word for word: case and spacing aside.
fn same_words(text: &str) -> String {
    text.split_whitespace().collect::<String>().to_lowercase()
}

fn clean(item: &NewSuggestion) -> Result<NewSuggestion, String> {
    let title = one_line(&item.title, MAX_TITLE_CHARS);
    let why = one_line(&item.why, MAX_WHY_CHARS);
    let action = block(&item.action, MAX_ACTION_CHARS);
    if title.is_empty() || action.is_empty() {
        return Err("each item needs a `title` and an `action`".to_owned());
    }
    let topic = one_line(&item.topic, MAX_TOPIC_CHARS);
    let topic = if topic.is_empty() { one_line(&title, MAX_TOPIC_CHARS) } else { topic };
    Ok(NewSuggestion { title, why, action, topic })
}

impl SuggestionStore {
    pub fn new(root: &Path) -> Self {
        Self { path: root.join(FILE), journal: Journal::new(root, "suggestions") }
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

    /// Every item kept, oldest first.
    pub fn list(&self) -> Vec<Suggestion> {
        self.read().items
    }

    pub fn get(&self, id: u64) -> Option<Suggestion> {
        self.list().into_iter().find(|item| item.id == id)
    }

    pub fn suppressions(&self) -> Vec<Suppression> {
        self.read().suppressions
    }

    /// Items put off with 나중에 that may be offered once more.
    pub fn deferred(&self) -> Vec<Suggestion> {
        self.list()
            .into_iter()
            .filter(|item| item.state == ItemState::Later && item.again_of.is_none())
            .collect()
    }

    /// Items he has not answered: still open, or lapsed in the last [`LAPSE_DAYS`] days.
    pub fn unanswered(&self, now: DateTime<Utc>) -> Vec<Suggestion> {
        let recent = |item: &Suggestion| {
            parse_time(&item.at).is_none_or(|at| now - at < Duration::days(LAPSE_DAYS * 2))
        };
        self.list()
            .into_iter()
            .filter(|item| {
                item.state == ItemState::Open
                    || (item.state == ItemState::Lapsed && item.answered_at.is_none())
            })
            .filter(recent)
            .collect()
    }

    /// Keeps a card of at most [`MAX_ITEMS`] items. Items that repeat an unanswered one, that
    /// were put off and already offered again, or whose topic he stopped, are dropped (and said
    /// why); one whose title repeats an item put off once is that item offered again.
    pub fn propose(
        &self,
        kind: Kind,
        items: &[NewSuggestion],
        outside: bool,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Proposed, StoreError> {
        if items.is_empty() {
            return Err(StoreError::Invalid("give at least one item".to_owned()));
        }
        if items.len() > MAX_ITEMS {
            return Err(StoreError::Invalid(format!("at most {MAX_ITEMS} items on a card")));
        }
        let cleaned: Vec<NewSuggestion> =
            items.iter().map(clean).collect::<Result<_, _>>().map_err(StoreError::Invalid)?;
        let stamp = now.to_rfc3339();
        let (proposed, again) = self.modify(|stored| {
            let mut proposed = Proposed::default();
            let mut again: Vec<(Suggestion, Suggestion)> = Vec::new();
            let mut taken: Vec<String> = Vec::new();
            let mut fresh: Vec<Suggestion> = Vec::new();
            let batch = stored.next_batch + 1;
            for item in cleaned {
                let title = same_words(&item.title);
                let topic = same_words(&item.topic);
                let mut drop =
                    |why: &str| proposed.dropped.push((item.title.clone(), why.to_owned()));
                if taken.contains(&title) {
                    drop("the same title twice on one card");
                    continue;
                }
                if stored
                    .suppressions
                    .iter()
                    .any(|s| same_words(&s.topic) == topic || same_words(&s.title) == title)
                {
                    drop("he said 그만 (stop) to this kind of proposal");
                    continue;
                }
                let last = stored
                    .items
                    .iter()
                    .filter(|earlier| same_words(&earlier.title) == title)
                    .max_by_key(|earlier| earlier.id)
                    .cloned();
                let mut again_of = None;
                match last.as_ref().map(|earlier| earlier.state) {
                    Some(ItemState::Lapsed)
                        if last.as_ref().is_some_and(|e| e.answered_at.is_some()) =>
                    {
                        drop("put off and not offered again in time; it is not offered again");
                        continue;
                    }
                    Some(ItemState::Open | ItemState::Lapsed) => {
                        drop("proposed before and not answered; never repeat it");
                        continue;
                    }
                    Some(ItemState::Stopped) => {
                        drop("he said 그만 (stop) to it");
                        continue;
                    }
                    Some(ItemState::Later) => {
                        let Some(earlier) = last.as_ref().filter(|e| e.again_of.is_none()) else {
                            drop("put off twice; it is not offered again");
                            continue;
                        };
                        again_of = Some(earlier.id);
                    }
                    Some(ItemState::Again | ItemState::Doing) | None => {}
                }
                stored.next += 1;
                let made = Suggestion {
                    id: stored.next,
                    batch,
                    kind,
                    title: item.title.clone(),
                    why: item.why,
                    action: item.action,
                    topic: item.topic,
                    state: ItemState::Open,
                    at: stamp.clone(),
                    answered_at: None,
                    again_of,
                    outside,
                    task: origin.task.clone(),
                };
                if let Some(earlier) = again_of
                    && let Some(old) = stored.items.iter_mut().find(|e| e.id == earlier)
                {
                    let before = old.clone();
                    old.state = ItemState::Again;
                    again.push((before, old.clone()));
                }
                taken.push(title);
                fresh.push(made);
            }
            if !fresh.is_empty() {
                stored.next_batch = batch;
                proposed.batch = Some(batch);
                stored.items.extend(fresh.iter().cloned());
                proposed.shown = fresh;
                trim(&mut stored.items);
            }
            Ok((proposed, again))
        })?;
        for (before, after) in &again {
            self.journal.record(origin, "again", &after.label(), Some(before), Some(after));
        }
        if let Some(batch) = proposed.batch {
            let card = serde_json::json!({"kind": kind.as_str(), "items": proposed.shown});
            self.journal.record(origin, "propose", &format!("card {batch}"), None, Some(&card));
        }
        Ok(proposed)
    }

    /// His answer to item `id`. 그만 keeps a suppression of its topic.
    pub fn answer(
        &self,
        id: u64,
        answer: Answer,
        origin: &Origin,
        now: DateTime<Utc>,
    ) -> Result<Suggestion, StoreError> {
        let (before, after) = self.modify(|stored| {
            let item = stored.items.iter_mut().find(|i| i.id == id).ok_or(StoreError::NotFound)?;
            if !item.open_at(now) {
                return Err(StoreError::Invalid("this suggestion is no longer open".to_owned()));
            }
            let before = item.clone();
            item.state = match answer {
                Answer::Do => ItemState::Doing,
                Answer::Later => ItemState::Later,
                Answer::Stop => ItemState::Stopped,
            };
            item.answered_at = Some(now.to_rfc3339());
            let after = item.clone();
            if answer == Answer::Stop
                && !stored
                    .suppressions
                    .iter()
                    .any(|s| same_words(&s.topic) == same_words(&after.topic))
            {
                stored.suppressions.push(Suppression {
                    topic: after.topic.clone(),
                    title: after.title.clone(),
                    item: after.id,
                    at: now.to_rfc3339(),
                });
                let over = stored.suppressions.len().saturating_sub(MAX_SUPPRESSIONS);
                stored.suppressions.drain(..over);
            }
            Ok((before, after))
        })?;
        self.journal.record(origin, answer.as_str(), &after.label(), Some(&before), Some(&after));
        Ok(after)
    }

    /// A round (a review, the day's plan) that started at `started` is over: what was put off
    /// before it and not offered again in it lapses, and so does what stayed open too long.
    /// Returns what lapsed.
    pub fn end_round(&self, started: DateTime<Utc>, now: DateTime<Utc>) -> Vec<Suggestion> {
        let changed = self.modify(|stored| {
            let mut changed = Vec::new();
            for item in &mut stored.items {
                let put_off_before = item.state == ItemState::Later
                    && item
                        .answered_at
                        .as_deref()
                        .and_then(parse_time)
                        .is_some_and(|at| at < started);
                let stale = item.state == ItemState::Open && !item.open_at(now);
                if put_off_before || stale {
                    let before = item.clone();
                    item.state = ItemState::Lapsed;
                    changed.push((before, item.clone()));
                }
            }
            Ok(changed)
        });
        let changed = changed.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot lapse old suggestions");
            Vec::new()
        });
        for (before, after) in &changed {
            self.journal.record(
                &Origin::system(),
                "lapse",
                &after.label(),
                Some(before),
                Some(after),
            );
        }
        changed.into_iter().map(|(_, after)| after).collect()
    }
}

/// Keeps the newest [`MAX_KEPT`] items, dropping the oldest that are no longer open.
fn trim(items: &mut Vec<Suggestion>) {
    while items.len() > MAX_KEPT {
        match items.iter().position(|item| item.state != ItemState::Open) {
            Some(at) => {
                items.remove(at);
            }
            None => {
                items.remove(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-25T14:00:00+09:00").expect("time").with_timezone(&Utc)
    }

    fn item(title: &str, topic: &str) -> NewSuggestion {
        NewSuggestion {
            title: title.to_owned(),
            why: "이번 주 목표".to_owned(),
            action: format!("{title} 해줘"),
            topic: topic.to_owned(),
        }
    }

    fn store() -> (tempfile::TempDir, SuggestionStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = SuggestionStore::new(dir.path());
        (dir, store)
    }

    #[test]
    fn a_card_holds_at_most_three_and_answers_change_its_items_once() {
        let (dir, store) = store();
        let origin = Origin::claude("desk");
        let four: Vec<NewSuggestion> = (0..4).map(|n| item(&format!("일 {n}"), "")).collect();
        assert!(store.propose(Kind::Review, &four, false, &origin, now()).is_err());
        let card = store
            .propose(
                Kind::Review,
                &[item("견적 비교표 마무리", "견적"), item("메일 정리", "메일")],
                false,
                &origin,
                now(),
            )
            .expect("proposed");
        assert_eq!(card.batch, Some(1));
        assert_eq!(card.shown.len(), 2);
        assert_eq!(card.shown[1].topic, "메일");
        let first = card.shown[0].id;
        let done = store.answer(first, Answer::Do, &Origin::user(), now()).expect("answered");
        assert_eq!(done.state, ItemState::Doing);
        assert!(store.answer(first, Answer::Later, &Origin::user(), now()).is_err(), "once");
        // Three days on, the other one is no longer open.
        let late = now() + Duration::days(LAPSE_DAYS);
        assert!(store.answer(card.shown[1].id, Answer::Do, &Origin::user(), late).is_err());
        let again = SuggestionStore::new(dir.path()).list();
        assert_eq!(again.len(), 2, "kept on disk");
        let actions: Vec<String> = store
            .journal()
            .read(10)
            .iter()
            .filter_map(|e| e["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(actions, ["propose", "do"]);
    }

    #[test]
    fn unanswered_items_are_never_repeated_word_for_word() {
        let (_dir, store) = store();
        let origin = Origin::claude("desk");
        store
            .propose(Kind::Review, &[item("메일 정리", "메일")], false, &origin, now())
            .expect("first");
        let next = store
            .propose(
                Kind::Review,
                &[item("메일  정리", "메일"), item("견적 확인", "")],
                false,
                &origin,
                now(),
            )
            .expect("second");
        assert_eq!(next.shown.len(), 1);
        assert_eq!(next.shown[0].title, "견적 확인");
        assert!(next.dropped[0].1.contains("not answered"), "{:?}", next.dropped);
        let none = store
            .propose(Kind::Review, &[item("메일 정리", "")], false, &origin, now())
            .expect("third");
        assert_eq!((none.batch, none.shown.len()), (None, 0), "no card for nothing new");
        assert_eq!(store.unanswered(now()).len(), 2);
    }

    #[test]
    fn put_off_items_come_back_once_and_stopped_topics_never() {
        let (_dir, store) = store();
        let origin = Origin::claude("desk");
        let card = store
            .propose(
                Kind::Today,
                &[item("견적 비교표 마무리", "견적"), item("뉴스 요약", "뉴스")],
                false,
                &origin,
                now(),
            )
            .expect("card");
        let (later, stop) = (card.shown[0].id, card.shown[1].id);
        store.answer(later, Answer::Later, &Origin::user(), now()).expect("later");
        store.answer(stop, Answer::Stop, &Origin::user(), now()).expect("stop");
        assert_eq!(store.suppressions()[0].topic, "뉴스");
        assert_eq!(store.deferred().len(), 1);
        // The next review offers it again; a news item of any title is dropped.
        let started = now() + Duration::hours(4);
        let next = store
            .propose(
                Kind::Review,
                &[item("견적 비교표 마무리", "견적"), item("오늘의 뉴스", "뉴스")],
                false,
                &origin,
                started,
            )
            .expect("next");
        assert_eq!(next.shown.len(), 1);
        assert_eq!(next.shown[0].again_of, Some(later));
        assert!(next.dropped[0].1.contains("그만"));
        assert_eq!(store.get(later).map(|i| i.state), Some(ItemState::Again));
        assert!(store.end_round(started, started).is_empty());
        // Put off again: not offered a third time.
        store.answer(next.shown[0].id, Answer::Later, &Origin::user(), started).expect("later");
        assert!(store.deferred().is_empty(), "only items put off once are offered again");
        let third = started + Duration::hours(5);
        let none = store
            .propose(Kind::Review, &[item("견적 비교표 마무리", "견적")], false, &origin, third)
            .expect("third");
        assert!(none.shown.is_empty());
        let lapsed = store.end_round(third, third);
        assert_eq!(lapsed.len(), 1, "the twice put off item lapses after the round");
    }

    #[test]
    fn an_item_put_off_and_not_offered_again_lapses_after_the_next_round() {
        let (_dir, store) = store();
        let origin = Origin::claude("desk");
        let card = store
            .propose(Kind::Review, &[item("보고서 초안", "")], false, &origin, now())
            .expect("card");
        store.answer(card.shown[0].id, Answer::Later, &Origin::user(), now()).expect("later");
        let round = now() + Duration::hours(5);
        let lapsed = store.end_round(round, round);
        assert_eq!(lapsed.len(), 1);
        assert!(store.deferred().is_empty());
    }

    #[test]
    fn an_old_file_and_no_file_load() {
        let (dir, store) = store();
        assert!(store.list().is_empty() && store.suppressions().is_empty());
        std::fs::write(
            dir.path().join(FILE),
            r#"{"items":[{"id":1,"batch":1,"kind":"review","title":"t","why":"w","action":"a",
                "state":"open","at":"2026-11-25T05:00:00Z"}]}"#,
        )
        .expect("write");
        let items = store.list();
        assert_eq!((items[0].topic.as_str(), items[0].again_of), ("", None));
    }
}
