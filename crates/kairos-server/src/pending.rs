//! Cards that wait for the owner: approvals, questions and checkpoints, one file each in
//! `pending/` of the data directory.
//!
//! Nothing waits in memory. A run that needs an answer parks the card here and goes on (or
//! ends); his answer, read back from here, resumes the work. A restart keeps every card.
//! An approved action is used once: the resumed run makes the same call again and the host
//! finds it here.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use kairos_core::rules::RuleOffer;
use serde::{Deserialize, Serialize};

use crate::{events::TaskError, rules_api::Remember, store::write_atomic};

pub const DIR: &str = "pending";
/// Who a card belongs to when the desk parked it.
pub const DESK: &str = "desk";

/// What a card asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ask {
    Approval {
        action: String,
        reasons: Vec<String>,
        #[serde(default)]
        offer: Option<RuleOffer>,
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

/// How a card was answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Answer {
    Approved {
        #[serde(default)]
        remember: Option<Remember>,
    },
    Denied,
    Answered {
        /// `None` when he skipped the question.
        text: Option<String>,
    },
    /// The work it belonged to ended (stopped, or failed) before he answered.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub id: u64,
    /// [`DESK`] or the job's id.
    pub owner: String,
    #[serde(flatten)]
    pub ask: Ask,
    pub created_at: String,
    #[serde(default)]
    pub answer: Option<Answer>,
    #[serde(default)]
    pub answered_at: Option<String>,
    /// The approved action was made again and went through.
    #[serde(default)]
    pub used: bool,
}

impl Pending {
    pub fn is_open(&self) -> bool {
        self.answer.is_none()
    }

    /// The label the model and the owner see: `A-7` for an approval, `Q-3` for a question.
    pub fn label(&self) -> String {
        match self.ask {
            Ask::Approval { .. } => format!("A-{}", self.id),
            Ask::Question { .. } | Ask::Checkpoint { .. } => format!("Q-{}", self.id),
        }
    }
}

pub struct PendingStore {
    dir: PathBuf,
    items: Mutex<BTreeMap<u64, Pending>>,
}

impl PendingStore {
    /// Reads every card in `root/pending`. A file that does not parse is skipped.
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
                    serde_json::from_str::<Pending>(&text).map_err(|e| e.to_string())
                }) {
                    Ok(item) => {
                        items.insert(item.id, item);
                    }
                    Err(error) => tracing::warn!(%error, path = %path.display(), "skipping a card"),
                }
            }
        }
        Self { dir, items: Mutex::new(items) }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<u64, Pending>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, item: &Pending) {
        let written = fs::create_dir_all(&self.dir)
            .and_then(|()| write_atomic(&self.dir.join(format!("{}.json", item.id)), item));
        if let Err(error) = written {
            tracing::warn!(%error, id = item.id, "cannot save a card");
        }
    }

    /// Parks a new card and returns it. Numbers count up across restarts.
    pub fn park(&self, owner: &str, ask: Ask) -> Pending {
        let mut items = self.lock();
        let id = items.keys().next_back().map_or(1, |last| last + 1);
        let item = Pending {
            id,
            owner: owner.to_owned(),
            ask,
            created_at: chrono::Local::now().to_rfc3339(),
            answer: None,
            answered_at: None,
            used: false,
        };
        self.save(&item);
        items.insert(id, item.clone());
        item
    }

    pub fn get(&self, id: u64) -> Option<Pending> {
        self.lock().get(&id).cloned()
    }

    /// Cards still waiting for the owner, oldest first.
    pub fn open(&self) -> Vec<Pending> {
        self.lock().values().filter(|item| item.is_open()).cloned().collect()
    }

    pub fn open_for(&self, owner: &str) -> Vec<Pending> {
        self.lock().values().filter(|item| item.is_open() && item.owner == owner).cloned().collect()
    }

    /// Records his answer. Refused when the card is gone or was answered already.
    pub fn resolve(&self, id: u64, answer: Answer) -> Result<Pending, TaskError> {
        let mut items = self.lock();
        let Some(item) = items.get_mut(&id) else { return Err(TaskError::NotFound) };
        if !item.is_open() {
            return Err(TaskError::Conflict("이미 답하신 확인이에요.".to_owned()));
        }
        item.answer = Some(answer);
        item.answered_at = Some(chrono::Local::now().to_rfc3339());
        let item = item.clone();
        self.save(&item);
        Ok(item)
    }

    /// Closes every open card of `owner` (its work ended without the answer).
    pub fn close_for(&self, owner: &str) -> Vec<Pending> {
        let ids: Vec<u64> = self.open_for(owner).iter().map(|item| item.id).collect();
        ids.into_iter().filter_map(|id| self.resolve(id, Answer::Closed).ok()).collect()
    }

    /// An approval of `owner` for exactly `action` that was granted and not used yet: marks it
    /// used and returns how long he wanted it remembered.
    pub fn take_approved(&self, owner: &str, action: &str) -> Option<Option<Remember>> {
        let mut items = self.lock();
        let item = items.values_mut().rev().find(|item| {
            item.owner == owner
                && !item.used
                && matches!(&item.ask, Ask::Approval { action: asked, .. } if asked == action)
                && matches!(item.answer, Some(Answer::Approved { .. }))
        })?;
        item.used = true;
        let remember = match &item.answer {
            Some(Answer::Approved { remember }) => *remember,
            _ => None,
        };
        let item = item.clone();
        self.save(&item);
        Some(remember)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_survive_a_reload_and_an_approval_is_used_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = PendingStore::load(dir.path());
        let first = store.park(
            "job-1",
            Ask::Approval { action: "Run: rm x".to_owned(), reasons: vec![], offer: None },
        );
        let second = store.park("job-1", Ask::Question { question: "어느 쪽?".to_owned() });
        assert_eq!((first.id, second.id), (1, 2));
        assert_eq!(first.label(), "A-1");
        assert_eq!(second.label(), "Q-2");

        let store = PendingStore::load(dir.path());
        assert_eq!(store.open().len(), 2);
        store.resolve(1, Answer::Approved { remember: None }).expect("approve");
        assert!(store.resolve(1, Answer::Denied).is_err(), "answered once");
        assert_eq!(store.take_approved("job-1", "Run: rm y"), None);
        assert_eq!(store.take_approved("job-2", "Run: rm x"), None);
        assert_eq!(store.take_approved("job-1", "Run: rm x"), Some(None));
        assert_eq!(store.take_approved("job-1", "Run: rm x"), None, "used once");

        let store = PendingStore::load(dir.path());
        assert_eq!(store.open_for("job-1").len(), 1);
        assert_eq!(store.close_for("job-1").len(), 1);
        assert!(store.open().is_empty());
        assert_eq!(store.park("desk", Ask::Question { question: "q".to_owned() }).id, 3);
    }
}
