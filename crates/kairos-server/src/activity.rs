//! What is going on across all tasks, for the app around the server: one
//! stream of events worth telling the user about, the counts behind the tray
//! icon, whether any task holds the screen, and what the user is looking at.
//!
//! The server decides, per event, whether the user should be told (settings,
//! quiet hours, and whether they are already looking at that conversation).
//! The desktop app turns `show` events into toasts; a plain browser tab does
//! the same with the web Notification API.

use std::{
    collections::HashMap,
    sync::{
        Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use kairos_core::{
    config::NotificationsConfig,
    notify::{self, Kind, Presence, Throttle, Verdict},
};
use serde::Serialize;
use tokio::sync::{broadcast, watch};

use crate::events::Status;

const BUFFER: usize = 256;
/// More toasts than this in a minute are dropped (requests for the user excepted).
const TOASTS_PER_MINUTE: usize = 10;
/// Longest text of a notification.
const MAX_TEXT_CHARS: usize = 200;

/// Something the user may want to know about.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notable {
    pub task_id: String,
    /// The conversation's title.
    pub title: String,
    /// `approval`, `question`, `finished`, `failed`, `notice`, `proactive` or `security`.
    pub kind: String,
    /// What to say; already short, plain text.
    pub text: String,
    /// The settings and the user's presence say this should be announced.
    pub show: bool,
    /// The card it is about, for a channel that can answer it (Telegram).
    #[serde(skip)]
    #[cfg_attr(test, ts(skip))]
    pub decision: Option<u64>,
    /// The whole text, for a channel with room for it (Telegram); `text` is cut for a toast.
    #[serde(skip)]
    #[cfg_attr(test, ts(skip))]
    pub full: String,
}

/// How many tasks are working and how many wait for the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub running: usize,
    /// Waiting for an approval or an answer.
    pub waiting: usize,
}

/// Shared by every task of one server.
pub struct Activity {
    notable: broadcast::Sender<Notable>,
    settings: RwLock<NotificationsConfig>,
    presence: Mutex<Option<(Presence, Instant)>>,
    /// The app's window is shown; a hidden window cannot be looked at.
    window_shown: AtomicBool,
    statuses: Mutex<HashMap<String, Status>>,
    counts: watch::Sender<Counts>,
    screen_users: AtomicUsize,
    screen: watch::Sender<bool>,
    throttle: Mutex<Throttle>,
}

impl Default for Activity {
    fn default() -> Self {
        Self::new()
    }
}

impl Activity {
    pub fn new() -> Self {
        Self {
            notable: broadcast::channel(BUFFER).0,
            settings: RwLock::new(NotificationsConfig::default()),
            presence: Mutex::new(None),
            window_shown: AtomicBool::new(true),
            statuses: Mutex::new(HashMap::new()),
            counts: watch::channel(Counts::default()).0,
            screen_users: AtomicUsize::new(0),
            screen: watch::channel(false).0,
            throttle: Mutex::new(Throttle::new(Duration::from_secs(60), TOASTS_PER_MINUTE)),
        }
    }

    /// Events worth telling the user about, from every task.
    pub fn subscribe(&self) -> broadcast::Receiver<Notable> {
        self.notable.subscribe()
    }

    /// The tray's numbers; changes whenever a task starts, waits or ends.
    pub fn counts(&self) -> watch::Receiver<Counts> {
        self.counts.subscribe()
    }

    /// Whether any task holds the screen; changes on start and stop of screen use.
    pub fn screen_in_use(&self) -> watch::Receiver<bool> {
        self.screen.subscribe()
    }

    /// New notification settings, in effect for the next event.
    pub fn set_settings(&self, settings: NotificationsConfig) {
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) = settings;
    }

    pub fn settings(&self) -> NotificationsConfig {
        self.settings.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The page reported the focus within the last minute, with the window shown.
    pub fn focused_recently(&self) -> bool {
        self.window_shown.load(Ordering::Relaxed)
            && lock(&self.presence).as_ref().is_some_and(|(presence, at)| {
                presence.focused && at.elapsed() <= notify::PRESENCE_TTL
            })
    }

    /// What the page last reported. `None` forgets it.
    pub fn set_presence(&self, presence: Option<Presence>) {
        *lock(&self.presence) = presence.map(|presence| (presence, Instant::now()));
    }

    /// The app tells whether its window is shown (not hidden to the tray).
    pub fn set_window_shown(&self, shown: bool) {
        self.window_shown.store(shown, Ordering::Relaxed);
    }

    /// Records a task's status and updates the counts.
    pub(crate) fn set_status(&self, id: &str, status: Status) {
        let mut statuses = lock(&self.statuses);
        if statuses.get(id) == Some(&status) {
            return;
        }
        if status.is_active() {
            statuses.insert(id.to_owned(), status);
        } else {
            statuses.remove(id);
        }
        let counts = Counts {
            running: statuses.values().filter(|s| **s == Status::Running).count(),
            waiting: statuses
                .values()
                .filter(|s| matches!(s, Status::WaitingApproval | Status::WaitingAnswer))
                .count(),
        };
        drop(statuses);
        self.counts.send_if_modified(|current| {
            let changed = *current != counts;
            *current = counts;
            changed
        });
    }

    /// A task started or stopped using the screen.
    pub(crate) fn screen_use(&self, active: bool) {
        let now = if active {
            self.screen_users.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            // Saturating decrement as an explicit compare-exchange loop.
            let mut current = self.screen_users.load(Ordering::Acquire);
            loop {
                let next = current.saturating_sub(1);
                match self.screen_users.compare_exchange_weak(
                    current,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break next,
                    Err(seen) => current = seen,
                }
            }
        };
        self.screen.send_if_modified(|current| {
            let changed = *current != (now > 0);
            *current = now > 0;
            changed
        });
    }

    /// Announces something about a task, deciding whether it should be shown.
    pub(crate) fn emit(&self, task_id: &str, title: &str, kind: Kind, text: &str) {
        self.emit_full(task_id, title, kind, text, None);
    }

    /// Like [`Activity::emit`], about card `decision` when there is one; `text` is kept whole
    /// for the channels that have room for it.
    pub(crate) fn emit_full(
        &self,
        task_id: &str,
        title: &str,
        kind: Kind,
        text: &str,
        decision: Option<u64>,
    ) {
        let verdict = {
            let settings = self.settings.read().unwrap_or_else(PoisonError::into_inner);
            notify::verdict(&settings, kind, chrono::Local::now().time())
        };
        // A security alert is never held back because the conversation is open on screen.
        let seen = kind != Kind::Security && self.window_shown.load(Ordering::Relaxed) && {
            let presence = lock(&self.presence);
            let current = presence.as_ref().map(|(presence, at)| (presence, at.elapsed()));
            // The thread is what the page shows when no record is open.
            let thread = Presence { task: Some("~thread".to_owned()), focused: true };
            match current {
                Some((presence, age)) if task_id == "~thread" && presence.task.is_none() => {
                    notify::seen_by_user(Some((&thread, age)), task_id) && presence.focused
                }
                other => notify::seen_by_user(other, task_id),
            }
        };
        let show = verdict == Verdict::Show
            && !seen
            && (kind.needs_user() || lock(&self.throttle).allow(Instant::now()));
        let _ = self.notable.send(Notable {
            task_id: task_id.to_owned(),
            title: title.to_owned(),
            kind: kind.as_str().to_owned(),
            text: short(text),
            show,
            decision,
            full: text.chars().take(3500).collect(),
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The first line of `text`, cut to a length a toast can show.
pub(crate) fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_TEXT_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(MAX_TEXT_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(receiver: &mut broadcast::Receiver<Notable>) -> Notable {
        receiver.try_recv().expect("an event was sent")
    }

    #[test]
    fn events_reach_every_subscriber_with_the_policy_applied() {
        let activity = Activity::new();
        let mut first = activity.subscribe();
        let mut second = activity.subscribe();
        activity.emit("t1", "Title", Kind::Approval, "Run  rm -rf build\n now");
        let event = next(&mut first);
        assert_eq!(event, next(&mut second));
        assert_eq!(event.kind, "approval");
        assert_eq!(event.text, "Run rm -rf build now");
        assert!(event.show);
    }

    #[test]
    fn settings_decide_whether_an_event_is_shown() {
        let activity = Activity::new();
        let mut events = activity.subscribe();
        activity.set_settings(NotificationsConfig { finished: false, ..Default::default() });
        activity.emit("t1", "T", Kind::Finished, "done");
        assert!(!next(&mut events).show);
        activity.emit("t1", "T", Kind::Failed, "broke");
        assert!(next(&mut events).show);
        activity.set_settings(NotificationsConfig { enabled: false, ..Default::default() });
        activity.emit("t1", "T", Kind::Approval, "ok?");
        assert!(!next(&mut events).show);
    }

    #[test]
    fn a_conversation_in_view_is_not_announced_but_others_are() {
        let activity = Activity::new();
        let mut events = activity.subscribe();
        activity.set_presence(Some(Presence { task: Some("t1".to_owned()), focused: true }));
        activity.emit("t1", "T", Kind::Finished, "done");
        activity.emit("t2", "T", Kind::Finished, "done");
        assert!(!next(&mut events).show);
        assert!(next(&mut events).show);
        // A hidden window cannot be looked at.
        activity.set_window_shown(false);
        activity.emit("t1", "T", Kind::Finished, "done");
        assert!(next(&mut events).show);
        activity.set_window_shown(true);
        activity.set_presence(Some(Presence { task: Some("t1".to_owned()), focused: false }));
        activity.emit("t1", "T", Kind::Finished, "done");
        assert!(next(&mut events).show);
    }

    #[test]
    fn a_security_alert_is_shown_whatever_the_settings_the_hour_or_the_open_window_say() {
        let activity = Activity::new();
        let mut events = activity.subscribe();
        activity.set_settings(NotificationsConfig {
            enabled: false,
            quiet_hours: "00:00-23:59".to_owned(),
            quiet_allow_asks: false,
            ..Default::default()
        });
        activity.set_presence(Some(Presence { task: Some("t1".to_owned()), focused: true }));
        activity.emit("t1", "T", Kind::Security, "a protected file changed");
        let event = next(&mut events);
        assert_eq!(event.kind, "security");
        assert!(event.show);
        // And it is not cut by the flood limit either.
        for _ in 0..TOASTS_PER_MINUTE + 3 {
            activity.emit("t2", "T", Kind::Security, "again");
            assert!(next(&mut events).show);
        }
    }

    #[test]
    fn a_flood_of_toasts_is_cut_but_requests_still_get_through() {
        let activity = Activity::new();
        let mut events = activity.subscribe();
        for _ in 0..TOASTS_PER_MINUTE {
            activity.emit("t1", "T", Kind::Notice, "note");
            assert!(next(&mut events).show);
        }
        activity.emit("t1", "T", Kind::Notice, "one too many");
        assert!(!next(&mut events).show);
        activity.emit("t1", "T", Kind::Approval, "needs you");
        assert!(next(&mut events).show);
    }

    #[test]
    fn counts_follow_the_statuses() {
        let activity = Activity::new();
        let counts = activity.counts();
        assert_eq!(*counts.borrow(), Counts::default());
        activity.set_status("a", Status::Running);
        activity.set_status("b", Status::Running);
        assert_eq!(*counts.borrow(), Counts { running: 2, waiting: 0 });
        activity.set_status("b", Status::WaitingApproval);
        assert_eq!(*counts.borrow(), Counts { running: 1, waiting: 1 });
        activity.set_status("b", Status::WaitingAnswer);
        assert_eq!(*counts.borrow(), Counts { running: 1, waiting: 1 });
        activity.set_status("a", Status::Completed);
        activity.set_status("b", Status::Stopped);
        assert_eq!(*counts.borrow(), Counts::default());
    }

    #[test]
    fn screen_use_is_counted_across_tasks() {
        let activity = Activity::new();
        let screen = activity.screen_in_use();
        assert!(!*screen.borrow());
        activity.screen_use(true);
        assert!(*screen.borrow());
        activity.screen_use(true);
        activity.screen_use(false);
        assert!(*screen.borrow(), "one task still holds the screen");
        activity.screen_use(false);
        assert!(!*screen.borrow());
    }

    #[test]
    fn long_text_is_cut_to_one_short_line() {
        assert_eq!(short("a\n b"), "a b");
        let cut = short(&"가".repeat(500));
        assert_eq!(cut.chars().count(), MAX_TEXT_CHARS);
        assert!(cut.ends_with('…'));
    }
}
