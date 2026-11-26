//! The clock the agent reads, and the note that tells the model what time it is.
//!
//! The system prompt is frozen for the life of a conversation so the prompt
//! cache keeps hitting, which means it cannot carry the date. The note is a
//! message appended to the conversation instead. It is never edited or removed
//! afterwards: earlier turns stay byte-identical, so the cache and the
//! thinking blocks bound to them stay valid.

use chrono::{DateTime, FixedOffset, Local, Offset, Timelike, Utc};
use chrono_tz::Tz;
use kairos_llm::{Block, Message, Role};

/// Starts every note, so the loop and the history code can tell it from the owner's text.
pub const NOTE_PREFIX: &str = "[Kairos clock]";

/// Where the current time comes from. Tests set a fixed time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Clock {
    #[default]
    System,
    Fixed(DateTime<FixedOffset>),
}

impl Clock {
    pub fn now(&self) -> DateTime<FixedOffset> {
        match self {
            Self::System => Local::now().fixed_offset(),
            Self::Fixed(time) => *time,
        }
    }

    pub fn now_utc(&self) -> DateTime<Utc> {
        self.now().with_timezone(&Utc)
    }

    /// The owner's time zone, which promises are kept in: the system's, or for a fixed clock a
    /// zone with the clock's offset (the system's when it agrees).
    pub fn zone(&self) -> Tz {
        let system = system_zone();
        match self {
            Self::System => system
                .or_else(|| offset_zone(Local::now().offset().local_minus_utc()))
                .unwrap_or(Tz::UTC),
            Self::Fixed(at) => {
                let offset = at.offset().local_minus_utc();
                if let Some(zone) = system
                    && at.with_timezone(&zone).offset().fix().local_minus_utc() == offset
                {
                    return zone;
                }
                // Korea has kept +09:00 without daylight saving since 1988, and the owner lives
                // there, so a clock fixed at +09:00 (the tests') is his.
                if offset == 9 * 3600 {
                    return chrono_tz::Asia::Seoul;
                }
                offset_zone(offset).unwrap_or(Tz::UTC)
            }
        }
    }
}

/// The system's zone by its IANA name: `TZ` when it names one, else what the system says.
pub fn system_zone() -> Option<Tz> {
    let named = std::env::var("TZ").ok().and_then(|name| name.trim_start_matches(':').parse().ok());
    named.or_else(|| iana_time_zone::get_timezone().ok().and_then(|name| name.parse().ok()))
}

/// A zone that is always `offset` seconds east of UTC, for whole hours.
fn offset_zone(offset: i32) -> Option<Tz> {
    if offset % 3600 != 0 {
        return None;
    }
    let hours = offset / 3600;
    // POSIX names count the other way: Etc/GMT-9 is nine hours east.
    let name = match hours {
        0 => "UTC".to_owned(),
        east if east > 0 => format!("Etc/GMT-{east}"),
        west => format!("Etc/GMT+{}", -west),
    };
    name.parse().ok()
}

/// Facts the note may add to the time.
#[derive(Debug, Clone, Copy, Default)]
pub struct Presence {
    /// Whether the owner is working at the computer right now; `None` when unknown.
    pub at_computer: Option<bool>,
}

/// The text of the note for `now`: date, weekday, time to the minute and the
/// UTC offset (with the zone name when the system names one), so two notes in
/// the same minute are equal and only one of them is added.
pub fn note_text(now: &DateTime<FixedOffset>, presence: Presence) -> String {
    let offset = now.offset().local_minus_utc();
    let sign = if offset < 0 { '-' } else { '+' };
    let (hours, minutes) = (offset.abs() / 3600, offset.abs() % 3600 / 60);
    let zone =
        std::env::var("TZ").ok().filter(|name| name.contains('/')).map(|name| format!(", {name}"));
    let mut text = format!(
        "{NOTE_PREFIX} Current local time: {} {:02}:{:02} (UTC{sign}{hours:02}:{minutes:02}{}). \
         This is the real time now. It replaces any other date or time you were given earlier.",
        now.format("%Y-%m-%d %A"),
        now.hour(),
        now.minute(),
        zone.unwrap_or_default(),
    );
    match presence.at_computer {
        Some(true) => text.push_str(" The owner is using the computer right now."),
        Some(false) => text.push_str(" The owner has not touched the computer for a while."),
        None => {}
    }
    text
}

/// Whether `text` is one of the notes.
pub fn is_note(text: &str) -> bool {
    text.starts_with(NOTE_PREFIX)
}

/// The text of the newest note in the conversation.
fn newest_note(messages: &[Message]) -> Option<&str> {
    messages.iter().rev().find_map(|message| {
        message.content.iter().rev().filter_map(Block::as_text).find(|text| is_note(text))
    })
}

/// The conversation with the note for this request added, or `None` when none is
/// needed: the newest note already says the same, or the conversation does not end
/// with a user message (a note cannot follow an assistant message).
///
/// With `as_system`, the note is a message of its own with the `system` role, which
/// leaves the owner's message untouched; otherwise it is a text block at the end of
/// the last user message. Either way it is added, never edited, and the caller keeps
/// the result as the conversation from then on.
pub fn with_note(messages: &[Message], text: &str, as_system: bool) -> Option<Vec<Message>> {
    let last = messages.last()?;
    if last.role != Role::User || newest_note(messages) == Some(text) {
        return None;
    }
    let mut stamped = messages.to_vec();
    if as_system {
        stamped.push(Message::system_text(text));
    } else if let Some(last) = stamped.last_mut() {
        last.content.push(Block::text(text));
    }
    Some(stamped)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn time(day: u32, hour: u32, minute: u32) -> DateTime<FixedOffset> {
        FixedOffset::east_opt(9 * 3600)
            .expect("offset")
            .with_ymd_and_hms(2026, 11, day, hour, minute, 30)
            .single()
            .expect("time")
    }

    #[test]
    fn the_note_names_date_weekday_time_and_offset() {
        let text = note_text(&time(25, 14, 5), Presence::default());
        assert!(text.starts_with(
            "[Kairos clock] Current local time: 2026-11-25 Wednesday 14:05 (UTC+09:00"
        ));
        assert!(is_note(&text) && !is_note("hello"));
        assert_eq!(text, note_text(&time(25, 14, 5), Presence::default()));
        assert_ne!(text, note_text(&time(25, 14, 6), Presence::default()));
        let away = note_text(&time(25, 14, 5), Presence { at_computer: Some(false) });
        assert!(away.ends_with("has not touched the computer for a while."));
    }

    #[test]
    fn a_fixed_clock_does_not_move() {
        let clock = Clock::Fixed(time(3, 8, 0));
        assert_eq!(clock.now(), clock.now());
        assert_eq!(Clock::default().now().offset().local_minus_utc() % 60, 0);
    }

    #[test]
    fn a_fixed_clock_has_a_zone_with_its_offset() {
        let seoul = Clock::Fixed(time(25, 14, 5));
        let zone = seoul.zone();
        let at = time(25, 14, 5).with_timezone(&zone);
        assert_eq!(at.offset().fix().local_minus_utc(), 9 * 3600);
        assert_eq!(at.hour(), 14);
        let west = FixedOffset::west_opt(5 * 3600).expect("offset");
        let clock =
            Clock::Fixed(west.with_ymd_and_hms(2026, 7, 1, 9, 0, 0).single().expect("time"));
        assert_eq!(clock.now().with_timezone(&clock.zone()).hour(), 9);
        assert_eq!(offset_zone(0), Some(Tz::UTC));
        assert_eq!(offset_zone(5400), None);
    }

    #[test]
    fn a_note_follows_a_user_message_once_per_minute() {
        let history = vec![Message::user_text("hi")];
        let first = with_note(&history, "[Kairos clock] a", true).expect("added");
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].role, Role::System);
        // Same text again: nothing to add; a different one is appended after more history.
        assert!(with_note(&first, "[Kairos clock] a", true).is_none());
        let mut later = first;
        later.push(Message::assistant(vec![Block::text("ok")]));
        later.push(Message::user_text("and?"));
        assert!(with_note(&later, "[Kairos clock] a", true).is_none());
        let newer = with_note(&later, "[Kairos clock] b", true).expect("added");
        assert_eq!(newer.len(), later.len() + 1);
        assert_eq!(&newer[..later.len()], &later[..]);
    }

    #[test]
    fn without_system_messages_the_note_joins_the_last_user_message() {
        let history = vec![Message::user_text("hi")];
        let stamped = with_note(&history, "[Kairos clock] a", false).expect("added");
        assert_eq!(stamped.len(), 1);
        assert_eq!(stamped[0].content.len(), 2);
        assert_eq!(stamped[0].content[0], history[0].content[0]);
        assert_eq!(stamped[0].content[1].as_text(), Some("[Kairos clock] a"));
    }

    #[test]
    fn no_note_after_an_assistant_message_or_in_an_empty_conversation() {
        assert!(with_note(&[], "[Kairos clock] a", true).is_none());
        let history = vec![Message::user_text("hi"), Message::assistant(vec![Block::text("x")])];
        assert!(with_note(&history, "[Kairos clock] a", true).is_none());
    }
}
