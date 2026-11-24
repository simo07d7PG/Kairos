//! When a schedule fires: the time rules and the decision of what is due.
//!
//! Everything here is pure: the current time and the time zone are passed in,
//! so DST changes, month ends and restarts are tested without waiting.
//!
//! Wall-clock rules (once, daily, weekly) are in the zone's local time. A time
//! that does not exist (the hour skipped when clocks go forward) fires at the
//! first valid moment after the gap; a time that happens twice (clocks go back)
//! fires at the first of the two. Interval rules count absolute time from an
//! anchor, so they never drift.

use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
    Weekday,
};
use serde::{Deserialize, Serialize};

/// Shortest interval.
pub const MIN_INTERVAL_MINUTES: u32 = 15;
/// Longest interval (30 days).
pub const MAX_INTERVAL_MINUTES: u32 = 30 * 24 * 60;
/// A firing this much later than its time counts as missed (the app was off or asleep).
pub const GRACE: Duration = Duration::minutes(2);

const DATE_TIME: &str = "%Y-%m-%dT%H:%M";
/// Upper bound on occurrences counted while catching up.
const MAX_STEPS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rule {
    /// One time, local `YYYY-MM-DDTHH:MM`.
    Once { at: String },
    /// Every day, local `HH:MM`.
    Daily { time: String },
    /// On these days (1 = Monday ... 7 = Sunday), local `HH:MM`.
    Weekly { days: Vec<u8>, time: String },
    /// Every `minutes`, counted from `anchor` (RFC 3339; set when saved).
    Interval {
        minutes: u32,
        #[serde(default)]
        anchor: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleError {
    BadTime(String),
    BadDate(String),
    NoDays,
    BadDay(u8),
    IntervalTooShort,
    IntervalTooLong,
    BadAnchor(String),
    InThePast,
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTime(t) => write!(f, "time must look like 09:30, got {t:?}"),
            Self::BadDate(t) => {
                write!(f, "date and time must look like 2026-12-01T09:30, got {t:?}")
            }
            Self::NoDays => f.write_str("choose at least one weekday"),
            Self::BadDay(d) => write!(f, "weekday must be 1 (Monday) to 7 (Sunday), got {d}"),
            Self::IntervalTooShort => {
                write!(f, "an interval must be at least {MIN_INTERVAL_MINUTES} minutes")
            }
            Self::IntervalTooLong => f.write_str("an interval must be at most 30 days"),
            Self::BadAnchor(t) => write!(f, "interval anchor is not a valid time: {t:?}"),
            Self::InThePast => f.write_str("that time has already passed"),
        }
    }
}

impl std::error::Error for RuleError {}

enum Parsed {
    Once(NaiveDateTime),
    Daily(NaiveTime),
    Weekly(Vec<Weekday>, NaiveTime),
    Interval { step: Duration, anchor: DateTime<Utc> },
}

fn parse_time(text: &str) -> Result<NaiveTime, RuleError> {
    let bad = || RuleError::BadTime(text.to_owned());
    let (hour, minute) = text.trim().split_once(':').ok_or_else(bad)?;
    let digits = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(hour) && digits(minute)) {
        return Err(bad());
    }
    NaiveTime::from_hms_opt(hour.parse().map_err(|_| bad())?, minute.parse().map_err(|_| bad())?, 0)
        .ok_or_else(bad)
}

fn weekday(day: u8) -> Result<Weekday, RuleError> {
    Ok(match day {
        1 => Weekday::Mon,
        2 => Weekday::Tue,
        3 => Weekday::Wed,
        4 => Weekday::Thu,
        5 => Weekday::Fri,
        6 => Weekday::Sat,
        7 => Weekday::Sun,
        other => return Err(RuleError::BadDay(other)),
    })
}

/// The first moment `naive` exists in `tz`, as described in the module docs.
fn resolve<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => Some(t.with_timezone(&Utc)),
        LocalResult::None => {
            let mut probe = naive;
            for _ in 0..16 {
                probe += Duration::minutes(15);
                if let LocalResult::Single(t) | LocalResult::Ambiguous(t, _) =
                    tz.from_local_datetime(&probe)
                {
                    return Some(t.with_timezone(&Utc));
                }
            }
            None
        }
    }
}

impl Rule {
    fn parse(&self) -> Result<Parsed, RuleError> {
        Ok(match self {
            Self::Once { at } => Parsed::Once(
                NaiveDateTime::parse_from_str(at.trim(), DATE_TIME)
                    .map_err(|_| RuleError::BadDate(at.clone()))?,
            ),
            Self::Daily { time } => Parsed::Daily(parse_time(time)?),
            Self::Weekly { days, time } => {
                if days.is_empty() {
                    return Err(RuleError::NoDays);
                }
                let days = days.iter().map(|d| weekday(*d)).collect::<Result<Vec<_>, _>>()?;
                Parsed::Weekly(days, parse_time(time)?)
            }
            Self::Interval { minutes, anchor } => {
                if *minutes < MIN_INTERVAL_MINUTES {
                    return Err(RuleError::IntervalTooShort);
                }
                if *minutes > MAX_INTERVAL_MINUTES {
                    return Err(RuleError::IntervalTooLong);
                }
                let anchor = match anchor {
                    Some(text) => DateTime::parse_from_rfc3339(text)
                        .map_err(|_| RuleError::BadAnchor(text.clone()))?
                        .with_timezone(&Utc),
                    // Not saved yet: counts from the epoch, which only matters for validation.
                    None => DateTime::<Utc>::UNIX_EPOCH,
                };
                Parsed::Interval { step: Duration::minutes(i64::from(*minutes)), anchor }
            }
        })
    }

    /// Checks the rule as a user or Claude would save it at `now`: it must be
    /// well formed and a one-time rule must lie in the future.
    pub fn check<Tz: TimeZone>(&self, now: DateTime<Utc>, tz: &Tz) -> Result<(), RuleError> {
        let parsed = self.parse()?;
        if let Parsed::Once(at) = parsed
            && resolve(tz, at).is_none_or(|t| t <= now)
        {
            return Err(RuleError::InThePast);
        }
        Ok(())
    }

    /// The rule ready to store: an interval gets its anchor (`now`) if it has none.
    #[must_use]
    pub fn with_anchor(mut self, now: DateTime<Utc>) -> Self {
        if let Self::Interval { anchor, .. } = &mut self
            && anchor.is_none()
        {
            *anchor = Some(now.to_rfc3339());
        }
        self
    }

    /// The first occurrence strictly after `after`, or `None` when there is no
    /// later one (a one-time rule that has passed).
    pub fn next_after<Tz: TimeZone>(
        &self,
        after: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Option<DateTime<Utc>>, RuleError> {
        Ok(match self.parse()? {
            Parsed::Once(at) => resolve(tz, at).filter(|t| *t > after),
            Parsed::Daily(time) => next_on_days(after, tz, time, |_| true),
            Parsed::Weekly(days, time) => {
                next_on_days(after, tz, time, |date| days.contains(&date.weekday()))
            }
            Parsed::Interval { step, anchor } => {
                if after < anchor {
                    Some(anchor + step)
                } else {
                    let steps = (after - anchor).num_seconds() / step.num_seconds() + 1;
                    Some(anchor + step * i32::try_from(steps).unwrap_or(i32::MAX))
                }
            }
        })
    }

    /// The last occurrence after `after` that is not after `now`.
    pub fn latest_through<Tz: TimeZone>(
        &self,
        after: DateTime<Utc>,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Option<DateTime<Utc>>, RuleError> {
        if let Parsed::Interval { step, anchor } = self.parse()? {
            if now < anchor + step {
                return Ok(None);
            }
            let steps = (now - anchor).num_seconds() / step.num_seconds();
            let latest = anchor + step * i32::try_from(steps).unwrap_or(i32::MAX);
            return Ok((latest > after).then_some(latest));
        }
        let mut latest = None;
        let mut from = after;
        for _ in 0..MAX_STEPS {
            match self.next_after(from, tz)? {
                Some(next) if next <= now => {
                    latest = Some(next);
                    from = next;
                }
                _ => break,
            }
        }
        Ok(latest)
    }

    /// A short English description, for prompts and previews.
    pub fn describe(&self) -> String {
        match self {
            Self::Once { at } => format!("once at {}", at.replace('T', " ")),
            Self::Daily { time } => format!("daily at {time}"),
            Self::Weekly { days, time } => {
                let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                let list: Vec<&str> = days
                    .iter()
                    .filter_map(|d| names.get(usize::from(*d).wrapping_sub(1)).copied())
                    .collect();
                format!("weekly on {} at {time}", list.join(","))
            }
            Self::Interval { minutes, .. } => format!("every {minutes} minutes"),
        }
    }
}

fn next_on_days<Tz: TimeZone>(
    after: DateTime<Utc>,
    tz: &Tz,
    time: NaiveTime,
    allowed: impl Fn(NaiveDate) -> bool,
) -> Option<DateTime<Utc>> {
    let first: NaiveDate = after.with_timezone(tz).date_naive();
    (0..=800).find_map(|offset| {
        let date = first.checked_add_signed(Duration::days(offset))?;
        if !allowed(date) {
            return None;
        }
        resolve(tz, date.and_time(time)).filter(|t| *t > after)
    })
}

/// What a scheduler does with one schedule right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Nothing to do.
    Idle,
    /// Run it once. `at` is the latest occurrence that has come; `missed` says
    /// it was late (the app was off), which is why it is a catch-up run.
    Fire { at: DateTime<Utc>, missed: bool },
    /// It was missed and the schedule does not catch up: move on without running.
    Skip { at: DateTime<Utc> },
    /// A firing was held back (too many tasks running); try to start it again.
    Retry,
}

/// What a schedule needs for [`due`].
#[derive(Debug, Clone, Copy)]
pub struct Timing<'a> {
    pub rule: &'a Rule,
    pub enabled: bool,
    pub catch_up: bool,
    /// Occurrences up to this moment are done.
    pub anchor: DateTime<Utc>,
    /// A firing waits for room to start.
    pub pending: bool,
}

/// Decides what to do at `now`. However many occurrences were missed, at most
/// one run results, and the caller moves the anchor to `at` so none is counted twice.
pub fn due<Tz: TimeZone>(
    timing: &Timing<'_>,
    now: DateTime<Utc>,
    tz: &Tz,
) -> Result<Due, RuleError> {
    if !timing.enabled {
        return Ok(Due::Idle);
    }
    if timing.pending {
        return Ok(Due::Retry);
    }
    let Some(first) = timing.rule.next_after(timing.anchor, tz)? else {
        return Ok(Due::Idle);
    };
    if first > now {
        return Ok(Due::Idle);
    }
    let at = timing.rule.latest_through(timing.anchor, now, tz)?.unwrap_or(first);
    let missed = now - at > GRACE;
    Ok(if missed && !timing.catch_up { Due::Skip { at } } else { Due::Fire { at, missed } })
}

#[cfg(test)]
mod tests {
    use chrono_tz::{America::New_York, Asia::Seoul, Australia::Lord_Howe, Europe::London, Tz};

    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).expect("time").with_timezone(&Utc)
    }

    fn local(tz: &Tz, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        resolve(
            tz,
            NaiveDate::from_ymd_opt(y, mo, d).expect("date").and_hms_opt(h, mi, 0).expect("time"),
        )
        .expect("exists")
    }

    fn daily(time: &str) -> Rule {
        Rule::Daily { time: time.to_owned() }
    }

    #[test]
    fn once_fires_a_single_time() {
        let rule = Rule::Once { at: "2026-12-01T09:30".to_owned() };
        let before = local(&Seoul, 2026, 12, 1, 9, 0);
        let at = local(&Seoul, 2026, 12, 1, 9, 30);
        assert_eq!(rule.next_after(before, &Seoul), Ok(Some(at)));
        assert_eq!(rule.next_after(at, &Seoul), Ok(None));
        assert_eq!(rule.check(utc("2026-12-02T00:00:00Z"), &Seoul), Err(RuleError::InThePast));
        assert_eq!(rule.check(utc("2026-11-30T00:00:00Z"), &Seoul), Ok(()));
    }

    #[test]
    fn daily_crosses_month_and_year_ends() {
        let rule = daily("09:00");
        let mut at = local(&Seoul, 2026, 12, 30, 10, 0);
        let mut seen = Vec::new();
        for _ in 0..3 {
            at = rule.next_after(at, &Seoul).expect("valid").expect("always");
            seen.push(at.with_timezone(&Seoul).format("%Y-%m-%d %H:%M").to_string());
        }
        assert_eq!(seen, ["2026-12-31 09:00", "2027-01-01 09:00", "2027-01-02 09:00"]);
        // February in a leap year.
        let at = local(&Seoul, 2028, 2, 28, 10, 0);
        let next = rule.next_after(at, &Seoul).expect("valid").expect("always");
        assert_eq!(next.with_timezone(&Seoul).format("%m-%d").to_string(), "02-29");
    }

    #[test]
    fn weekly_picks_the_chosen_days() {
        // Monday and Friday.
        let rule = Rule::Weekly { days: vec![1, 5], time: "08:15".to_owned() };
        // 2026-11-24 is a Tuesday.
        let at = local(&Seoul, 2026, 11, 24, 12, 0);
        let first = rule.next_after(at, &Seoul).expect("valid").expect("some");
        assert_eq!(first.with_timezone(&Seoul).format("%Y-%m-%d %a").to_string(), "2026-11-27 Fri");
        let second = rule.next_after(first, &Seoul).expect("valid").expect("some");
        assert_eq!(
            second.with_timezone(&Seoul).format("%Y-%m-%d %a").to_string(),
            "2026-11-30 Mon"
        );
        assert!(Rule::Weekly { days: vec![], time: "08:00".to_owned() }.check(at, &Seoul).is_err());
        assert!(
            Rule::Weekly { days: vec![8], time: "08:00".to_owned() }.check(at, &Seoul).is_err()
        );
    }

    #[test]
    fn interval_does_not_drift() {
        let anchor = utc("2026-11-24T00:00:00Z");
        let rule = Rule::Interval { minutes: 90, anchor: Some(anchor.to_rfc3339()) };
        let mut at = anchor;
        for n in 1..=1000 {
            // The "late" scheduler passes in slightly later times each round.
            at = rule.next_after(at + Duration::seconds(37), &Seoul).expect("valid").expect("some");
            let expected = anchor + Duration::minutes(90 * n);
            assert_eq!(at, expected, "round {n}");
        }
        assert_eq!(
            rule.next_after(anchor - Duration::hours(5), &Seoul),
            Ok(Some(anchor + Duration::minutes(90)))
        );
    }

    #[test]
    fn intervals_have_limits() {
        let now = utc("2026-11-24T00:00:00Z");
        let short = Rule::Interval { minutes: 14, anchor: None };
        assert_eq!(short.check(now, &Seoul), Err(RuleError::IntervalTooShort));
        assert_eq!(Rule::Interval { minutes: 15, anchor: None }.check(now, &Seoul), Ok(()));
        assert!(Rule::Interval { minutes: 99_999, anchor: None }.check(now, &Seoul).is_err());
        let stored = Rule::Interval { minutes: 60, anchor: None }.with_anchor(now);
        assert_eq!(stored, Rule::Interval { minutes: 60, anchor: Some(now.to_rfc3339()) });
    }

    #[test]
    fn spring_forward_moves_a_missing_time_to_the_first_valid_moment() {
        // US clocks jump from 02:00 to 03:00 on 2027-03-14.
        let rule = daily("02:30");
        let before = local(&New_York, 2027, 3, 13, 12, 0);
        let on_the_day = rule.next_after(before, &New_York).expect("valid").expect("some");
        // 03:00 EDT is the first valid moment after the gap.
        assert_eq!(on_the_day, local(&New_York, 2027, 3, 14, 3, 0));
        // The next day is normal again, exactly 02:30.
        let next = rule.next_after(on_the_day, &New_York).expect("valid").expect("some");
        assert_eq!(next, local(&New_York, 2027, 3, 15, 2, 30));
        // A daily 03:30 time is unaffected.
        let ok = daily("03:30").next_after(before, &New_York).expect("valid").expect("some");
        assert_eq!(ok, local(&New_York, 2027, 3, 14, 3, 30));
    }

    #[test]
    fn fall_back_fires_once() {
        // US clocks go back from 02:00 to 01:00 on 2026-11-01; 01:30 happens twice.
        let rule = daily("01:30");
        let before = local(&New_York, 2026, 10, 31, 12, 0);
        let first = rule.next_after(before, &New_York).expect("valid").expect("some");
        assert_eq!(first, utc("2026-11-01T05:30:00Z")); // 01:30 EDT, the first one
        // After the first firing, including during the repeated hour, the next is the next day.
        let during = utc("2026-11-01T06:10:00Z"); // 01:10 EST
        let next = rule.next_after(during, &New_York).expect("valid").expect("some");
        assert_eq!(next, local(&New_York, 2026, 11, 2, 1, 30));
        assert_eq!(rule.next_after(first, &New_York).expect("valid"), Some(next));
    }

    #[test]
    fn half_hour_dst_and_london() {
        // Lord Howe skips 02:00 to 02:30 on 2026-10-04.
        let rule = daily("02:15");
        let before = local(&Lord_Howe, 2026, 10, 3, 12, 0);
        let day = rule.next_after(before, &Lord_Howe).expect("valid").expect("some");
        assert_eq!(day, local(&Lord_Howe, 2026, 10, 4, 2, 30));
        // London: 01:30 does not exist on 2027-03-28.
        let before = local(&London, 2027, 3, 27, 12, 0);
        let day = daily("01:30").next_after(before, &London).expect("valid").expect("some");
        assert_eq!(day, utc("2027-03-28T01:00:00Z")); // 02:00 BST
    }

    fn timing<'a>(rule: &'a Rule, anchor: DateTime<Utc>) -> Timing<'a> {
        Timing { rule, enabled: true, catch_up: true, anchor, pending: false }
    }

    #[test]
    fn due_fires_on_time_and_not_before() {
        let rule = daily("09:00");
        let anchor = local(&Seoul, 2026, 11, 23, 9, 0);
        let t = timing(&rule, anchor);
        assert_eq!(due(&t, local(&Seoul, 2026, 11, 24, 8, 59), &Seoul), Ok(Due::Idle));
        let at = local(&Seoul, 2026, 11, 24, 9, 0);
        assert_eq!(due(&t, at, &Seoul), Ok(Due::Fire { at, missed: false }));
        // 30 seconds late is still a normal firing.
        let late = at + Duration::seconds(30);
        assert_eq!(due(&t, late, &Seoul), Ok(Due::Fire { at, missed: false }));
        // After the anchor moves to the firing, it is idle again: no double firing after restart.
        let done = timing(&rule, at);
        assert_eq!(due(&done, late, &Seoul), Ok(Due::Idle));
        assert_eq!(due(&done, at + Duration::hours(23), &Seoul), Ok(Due::Idle));
    }

    #[test]
    fn many_missed_firings_run_once() {
        let rule = daily("09:00");
        let anchor = local(&Seoul, 2026, 11, 20, 9, 0);
        let t = timing(&rule, anchor);
        // Off for four days, back at 15:00.
        let now = local(&Seoul, 2026, 11, 24, 15, 0);
        let latest = local(&Seoul, 2026, 11, 24, 9, 0);
        assert_eq!(due(&t, now, &Seoul), Ok(Due::Fire { at: latest, missed: true }));
        // Having run, the anchor moves to the latest occurrence: no burst follows.
        let after = timing(&rule, latest);
        assert_eq!(due(&after, now, &Seoul), Ok(Due::Idle));
        // Without catch-up the missed firings are skipped, and the anchor still moves.
        let skipping = Timing { catch_up: false, ..t };
        assert_eq!(due(&skipping, now, &Seoul), Ok(Due::Skip { at: latest }));
    }

    #[test]
    fn interval_catch_up_runs_once() {
        let anchor = utc("2026-11-24T00:00:00Z");
        let rule = Rule::Interval { minutes: 60, anchor: Some(anchor.to_rfc3339()) };
        let t = timing(&rule, anchor);
        let now = utc("2026-11-24T10:20:00Z");
        assert_eq!(
            due(&t, now, &Seoul),
            Ok(Due::Fire { at: utc("2026-11-24T10:00:00Z"), missed: true })
        );
    }

    #[test]
    fn paused_and_pending_and_finished() {
        let rule = daily("09:00");
        let anchor = local(&Seoul, 2026, 11, 23, 9, 0);
        let now = local(&Seoul, 2026, 11, 24, 9, 0);
        assert_eq!(
            due(&Timing { enabled: false, ..timing(&rule, anchor) }, now, &Seoul),
            Ok(Due::Idle)
        );
        assert_eq!(
            due(&Timing { pending: true, ..timing(&rule, anchor) }, now, &Seoul),
            Ok(Due::Retry)
        );
        let once = Rule::Once { at: "2026-11-24T09:00".to_owned() };
        let at = local(&Seoul, 2026, 11, 24, 9, 0);
        assert_eq!(due(&timing(&once, anchor), now, &Seoul), Ok(Due::Fire { at, missed: false }));
        assert_eq!(due(&timing(&once, at), now + Duration::days(3), &Seoul), Ok(Due::Idle));
    }

    #[test]
    fn a_clock_set_back_never_fires_twice() {
        let rule = daily("09:00");
        let fired = local(&Seoul, 2026, 11, 24, 9, 0);
        let t = timing(&rule, fired);
        // The clock was moved back a day.
        assert_eq!(due(&t, fired - Duration::days(1), &Seoul), Ok(Due::Idle));
        assert_eq!(due(&t, fired + Duration::hours(1), &Seoul), Ok(Due::Idle));
    }

    #[test]
    fn descriptions_and_serde() {
        assert_eq!(daily("07:05").describe(), "daily at 07:05");
        assert_eq!(
            Rule::Weekly { days: vec![1, 3], time: "08:00".to_owned() }.describe(),
            "weekly on Mon,Wed at 08:00"
        );
        let rule: Rule =
            serde_json::from_str(r#"{"kind":"interval","minutes":30}"#).expect("parses");
        assert_eq!(rule, Rule::Interval { minutes: 30, anchor: None });
        assert!(serde_json::from_str::<Rule>(r#"{"kind":"hourly"}"#).is_err());
    }
}
