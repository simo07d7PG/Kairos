//! When the user is told about something: the policy for toasts and browser
//! notifications, as pure functions so it can be tested without a window.
//!
//! Also the syntax of the two settings that hold text: the quick-entry
//! shortcut (`Ctrl+Alt+Space`) and quiet hours (`22:00-08:00`).

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use chrono::NaiveTime;

use crate::config::NotificationsConfig;

/// What happened, from the user's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An action waits for approval.
    Approval,
    /// Claude asked a question.
    Question,
    /// A task finished.
    Finished,
    /// A task failed or stopped without finishing the work.
    Failed,
    /// Claude sent a note with the `notify` tool.
    Notice,
    /// A promise came due, or what a promise watches changed.
    Proactive,
    /// A file that grants power changed without Kairos or the user writing it.
    /// Always announced: no setting, quiet hours or open window holds it back.
    Security,
}

impl Kind {
    /// The user has to act, so these are the only ones allowed in quiet hours.
    pub fn needs_user(self) -> bool {
        matches!(self, Self::Approval | Self::Question | Self::Security)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Question => "question",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Notice => "notice",
            Self::Proactive => "proactive",
            Self::Security => "security",
        }
    }
}

/// A daily window, which may run past midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuietHours {
    start: NaiveTime,
    end: NaiveTime,
}

impl QuietHours {
    /// `HH:MM-HH:MM`. An empty text means no quiet hours.
    pub fn parse(text: &str) -> Result<Option<Self>, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let bad = || format!("quiet hours must look like 22:00-08:00, got {text:?}");
        let (start, end) = text.split_once('-').ok_or_else(bad)?;
        let time = |part: &str| {
            let part = part.trim();
            let (hour, minute) = part.split_once(':').ok_or_else(bad)?;
            let digits =
                |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
            if !(digits(hour, 2) && digits(minute, 2)) {
                return Err(bad());
            }
            NaiveTime::from_hms_opt(
                hour.parse().map_err(|_| bad())?,
                minute.parse().map_err(|_| bad())?,
                0,
            )
            .ok_or_else(bad)
        };
        let (start, end) = (time(start)?, time(end)?);
        if start == end {
            return Err("quiet hours must not start and end at the same time".to_owned());
        }
        Ok(Some(Self { start, end }))
    }

    /// Whether `now` is inside the window (start included, end excluded).
    pub fn contains(&self, now: NaiveTime) -> bool {
        if self.start < self.end {
            self.start <= now && now < self.end
        } else {
            now >= self.start || now < self.end
        }
    }
}

/// Why a notification is or is not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Show,
    /// Notifications, or this kind of them, are turned off.
    Off,
    /// Quiet hours hold it back.
    Quiet,
}

/// The settings' answer for one event at local time `now`.
pub fn verdict(config: &NotificationsConfig, kind: Kind, now: NaiveTime) -> Verdict {
    if kind == Kind::Security {
        return Verdict::Show;
    }
    if !config.enabled {
        return Verdict::Off;
    }
    let kind_on = match kind {
        Kind::Approval | Kind::Question => config.approvals,
        Kind::Finished => config.finished,
        Kind::Failed => config.failed,
        Kind::Notice => config.notices,
        Kind::Proactive => config.proactive,
        Kind::Security => true,
    };
    if !kind_on {
        return Verdict::Off;
    }
    // An invalid text cannot be saved, so it counts as "no quiet hours".
    let quiet = QuietHours::parse(&config.quiet_hours).ok().flatten();
    if quiet.is_some_and(|hours| hours.contains(now))
        && !(kind.needs_user() && config.quiet_allow_asks)
    {
        return Verdict::Quiet;
    }
    Verdict::Show
}

/// What the user is looking at, as the page last reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    /// The conversation open on screen, if any.
    pub task: Option<String>,
    /// The page has the keyboard focus (and its window is shown).
    pub focused: bool,
}

/// How long a report counts. The page repeats it more often than this, so a
/// closed tab stops suppressing notifications soon after.
pub const PRESENCE_TTL: Duration = Duration::from_secs(60);

/// The user is looking at this very conversation, so a toast would be noise.
pub fn seen_by_user(presence: Option<(&Presence, Duration)>, task_id: &str) -> bool {
    presence.is_some_and(|(presence, age)| {
        presence.focused && age <= PRESENCE_TTL && presence.task.as_deref() == Some(task_id)
    })
}

/// At most `max` events per `window`; used so a misbehaving task cannot
/// bury the user in toasts.
#[derive(Debug)]
pub struct Throttle {
    window: Duration,
    max: usize,
    seen: VecDeque<Instant>,
}

impl Throttle {
    pub fn new(window: Duration, max: usize) -> Self {
        Self { window, max, seen: VecDeque::new() }
    }

    /// Records the event and returns whether it is within the limit.
    pub fn allow(&mut self, now: Instant) -> bool {
        while self.seen.front().is_some_and(|first| now.duration_since(*first) >= self.window) {
            self.seen.pop_front();
        }
        if self.seen.len() >= self.max {
            return false;
        }
        self.seen.push_back(now);
        true
    }
}

const SHORTCUT_MODIFIERS: &[(&str, &str)] = &[
    ("ctrl", "Ctrl"),
    ("control", "Ctrl"),
    ("alt", "Alt"),
    ("option", "Alt"),
    ("shift", "Shift"),
    ("super", "Super"),
    ("win", "Super"),
    ("meta", "Super"),
];

/// Checks a global shortcut such as `Ctrl+Alt+Space` and returns it in the
/// spelling the settings keep. Empty text (shortcut off) is accepted. A
/// shortcut needs at least one modifier, so typing never triggers it, and
/// `Esc` is not allowed because Ctrl+Alt+Esc is the emergency stop.
pub fn parse_shortcut(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut key: Option<String> = None;
    for raw in text.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(format!("shortcut {text:?} has an empty part"));
        }
        if key.is_some() {
            return Err(format!("shortcut {text:?} must end with exactly one key"));
        }
        let lower = token.to_ascii_lowercase();
        if let Some((_, name)) = SHORTCUT_MODIFIERS.iter().find(|(alias, _)| *alias == lower) {
            if modifiers.contains(name) {
                return Err(format!("shortcut {text:?} repeats {name}"));
            }
            modifiers.push(name);
        } else {
            key = Some(canonical_key(&lower).ok_or_else(|| format!("unknown key {token:?}"))?);
        }
    }
    let key = key.ok_or_else(|| format!("shortcut {text:?} has no key"))?;
    if modifiers.is_empty() {
        return Err(format!("shortcut {text:?} needs a modifier such as Ctrl or Alt"));
    }
    // Always in this order, so equal shortcuts compare equal.
    let order = ["Ctrl", "Alt", "Shift", "Super"];
    modifiers.sort_by_key(|name| order.iter().position(|o| o == name));
    let mut parts: Vec<String> = modifiers.into_iter().map(str::to_owned).collect();
    parts.push(key);
    Ok(parts.join("+"))
}

fn canonical_key(lower: &str) -> Option<String> {
    let named = [
        ("space", "Space"),
        ("enter", "Enter"),
        ("return", "Enter"),
        ("tab", "Tab"),
        ("delete", "Delete"),
        ("del", "Delete"),
        ("insert", "Insert"),
        ("home", "Home"),
        ("end", "End"),
        ("pageup", "PageUp"),
        ("pagedown", "PageDown"),
        ("up", "Up"),
        ("arrowup", "Up"),
        ("down", "Down"),
        ("arrowdown", "Down"),
        ("left", "Left"),
        ("arrowleft", "Left"),
        ("right", "Right"),
        ("arrowright", "Right"),
    ];
    if let Some((_, name)) = named.iter().find(|(alias, _)| *alias == lower) {
        return Some((*name).to_owned());
    }
    let mut chars = lower.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
        (Some('f'), Some(_)) => {
            let number: u8 = lower[1..].parse().ok()?;
            (1..=24).contains(&number).then(|| format!("F{number}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).expect("valid time")
    }

    fn config(quiet: &str) -> NotificationsConfig {
        NotificationsConfig { quiet_hours: quiet.to_owned(), ..NotificationsConfig::default() }
    }

    #[test]
    fn quiet_hours_parse_and_reject_bad_text() {
        assert_eq!(QuietHours::parse(""), Ok(None));
        assert_eq!(QuietHours::parse("  "), Ok(None));
        assert!(QuietHours::parse("22:00-08:00").expect("valid").is_some());
        assert!(QuietHours::parse(" 09:30 - 17:45 ").expect("valid").is_some());
        for bad in [
            "22:00",
            "22-08",
            "25:00-08:00",
            "22:60-08:00",
            "8:00-9:00",
            "22:00-22:00",
            "a-b",
            "22:00-08:00-09:00",
        ] {
            assert!(QuietHours::parse(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn quiet_hours_cross_midnight() {
        let night = QuietHours::parse("22:00-08:00").expect("valid").expect("set");
        assert!(night.contains(at(22, 0)));
        assert!(night.contains(at(23, 59)));
        assert!(night.contains(at(0, 0)));
        assert!(night.contains(at(7, 59)));
        assert!(!night.contains(at(8, 0)));
        assert!(!night.contains(at(12, 0)));
        assert!(!night.contains(at(21, 59)));
        let day = QuietHours::parse("12:00-13:00").expect("valid").expect("set");
        assert!(day.contains(at(12, 30)));
        assert!(!day.contains(at(13, 0)));
        assert!(!day.contains(at(11, 59)));
    }

    #[test]
    fn kinds_can_be_turned_off_one_by_one() {
        let mut config = NotificationsConfig::default();
        assert_eq!(verdict(&config, Kind::Finished, at(12, 0)), Verdict::Show);
        config.finished = false;
        assert_eq!(verdict(&config, Kind::Finished, at(12, 0)), Verdict::Off);
        assert_eq!(verdict(&config, Kind::Failed, at(12, 0)), Verdict::Show);
        config.approvals = false;
        assert_eq!(verdict(&config, Kind::Approval, at(12, 0)), Verdict::Off);
        assert_eq!(verdict(&config, Kind::Question, at(12, 0)), Verdict::Off);
        config.enabled = false;
        assert_eq!(verdict(&config, Kind::Failed, at(12, 0)), Verdict::Off);
    }

    #[test]
    fn quiet_hours_let_only_requests_through() {
        let config = config("22:00-08:00");
        assert_eq!(verdict(&config, Kind::Approval, at(23, 0)), Verdict::Show);
        assert_eq!(verdict(&config, Kind::Question, at(3, 0)), Verdict::Show);
        for kind in [Kind::Finished, Kind::Failed, Kind::Notice] {
            assert_eq!(verdict(&config, kind, at(23, 0)), Verdict::Quiet);
            assert_eq!(verdict(&config, kind, at(9, 0)), Verdict::Show);
        }
    }

    #[test]
    fn security_alerts_are_never_held_back() {
        let quiet = NotificationsConfig {
            enabled: false,
            approvals: false,
            quiet_allow_asks: false,
            ..config("22:00-08:00")
        };
        assert_eq!(verdict(&quiet, Kind::Security, at(23, 0)), Verdict::Show);
        assert_eq!(
            verdict(&NotificationsConfig::default(), Kind::Security, at(12, 0)),
            Verdict::Show
        );
        assert!(Kind::Security.needs_user());
        assert_eq!(Kind::Security.as_str(), "security");
    }

    #[test]
    fn quiet_hours_can_hold_back_requests_too() {
        let config = NotificationsConfig { quiet_allow_asks: false, ..config("22:00-08:00") };
        assert_eq!(verdict(&config, Kind::Approval, at(23, 0)), Verdict::Quiet);
        assert_eq!(verdict(&config, Kind::Approval, at(9, 0)), Verdict::Show);
    }

    #[test]
    fn a_conversation_the_user_is_looking_at_is_not_announced() {
        let looking = Presence { task: Some("t1".to_owned()), focused: true };
        let fresh = Duration::from_secs(5);
        assert!(seen_by_user(Some((&looking, fresh)), "t1"));
        assert!(!seen_by_user(Some((&looking, fresh)), "t2"));
        assert!(!seen_by_user(None, "t1"));
        // A stale report no longer counts.
        assert!(!seen_by_user(Some((&looking, PRESENCE_TTL + Duration::from_secs(1))), "t1"));
        let away = Presence { task: Some("t1".to_owned()), focused: false };
        assert!(!seen_by_user(Some((&away, fresh)), "t1"));
        let home = Presence { task: None, focused: true };
        assert!(!seen_by_user(Some((&home, fresh)), "t1"));
    }

    #[test]
    fn throttle_allows_a_burst_then_recovers() {
        let start = Instant::now();
        let mut throttle = Throttle::new(Duration::from_secs(60), 3);
        assert!(throttle.allow(start));
        assert!(throttle.allow(start + Duration::from_secs(1)));
        assert!(throttle.allow(start + Duration::from_secs(2)));
        assert!(!throttle.allow(start + Duration::from_secs(3)));
        assert!(!throttle.allow(start + Duration::from_secs(59)));
        assert!(throttle.allow(start + Duration::from_secs(61)));
    }

    #[test]
    fn shortcuts_are_normalized() {
        assert_eq!(parse_shortcut("Ctrl+Alt+Space").as_deref(), Ok("Ctrl+Alt+Space"));
        assert_eq!(parse_shortcut("alt + ctrl + space").as_deref(), Ok("Ctrl+Alt+Space"));
        assert_eq!(parse_shortcut("control+shift+k").as_deref(), Ok("Ctrl+Shift+K"));
        assert_eq!(parse_shortcut("Win+F12").as_deref(), Ok("Super+F12"));
        assert_eq!(parse_shortcut("Ctrl+Alt+ArrowUp").as_deref(), Ok("Ctrl+Alt+Up"));
        assert_eq!(parse_shortcut("Ctrl+1").as_deref(), Ok("Ctrl+1"));
        assert_eq!(parse_shortcut(""), Ok(String::new()));
        assert_eq!(parse_shortcut("   "), Ok(String::new()));
    }

    #[test]
    fn bad_shortcuts_are_rejected() {
        for bad in [
            "Space",
            "Ctrl",
            "Ctrl+",
            "Ctrl+Alt",
            "Ctrl+Ctrl+K",
            "Ctrl+K+L",
            "Ctrl+Alt+Esc",
            "Ctrl+Alt+Escape",
            "Ctrl+Nope",
            "Ctrl+F25",
            "Ctrl+F0",
            "K+Ctrl",
            "Ctrl++K",
        ] {
            assert!(parse_shortcut(bad).is_err(), "{bad} should be rejected");
        }
    }
}
