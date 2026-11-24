//! The `notify` tool: a short note for the user that does not stop the task.
//!
//! The text comes from the model, so it is shown as data: control characters
//! become spaces and both fields are length-capped. A task may send only a
//! few notes, spaced apart, so a loop cannot flood the user with toasts.

use std::time::{Duration, Instant};

use serde_json::Value;

pub(super) const MAX_TITLE_CHARS: usize = 80;
pub(super) const MAX_BODY_CHARS: usize = 300;
/// Notes one run may send.
pub(super) const MAX_PER_RUN: usize = 10;
/// Least time between two notes of one run.
pub(super) const MIN_GAP: Duration = Duration::from_secs(5);

/// A parsed, cleaned note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Note {
    pub title: String,
    pub body: String,
}

/// Keeps one run's notes within the limits.
#[derive(Debug, Default)]
pub(super) struct Limiter {
    sent: usize,
    last: Option<Instant>,
}

impl Limiter {
    /// Records a note if the limits allow it; otherwise says why not.
    pub(super) fn admit(&mut self, now: Instant) -> Result<(), String> {
        if self.sent >= MAX_PER_RUN {
            return Err(format!(
                "Not sent: a task may send at most {MAX_PER_RUN} notes. Put what matters in your final report."
            ));
        }
        if let Some(last) = self.last
            && now.duration_since(last) < MIN_GAP
        {
            return Err(format!(
                "Not sent: notes must be at least {} seconds apart. Keep working and send the next one later.",
                MIN_GAP.as_secs()
            ));
        }
        self.sent += 1;
        self.last = Some(now);
        Ok(())
    }
}

/// One line of plain text: control characters and runs of whitespace become
/// single spaces, and at most `max` characters remain.
fn clean(text: &str, max: usize) -> String {
    let spaced: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut short: String = line.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Reads the tool input, or says what is wrong with it.
pub(super) fn parse(input: &Value) -> Result<Note, String> {
    let title = input
        .get("title")
        .and_then(Value::as_str)
        .map(|title| clean(title, MAX_TITLE_CHARS))
        .filter(|title| !title.is_empty())
        .ok_or("`title` must be a non-empty string.")?;
    let body = match input.get("body") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(body)) => clean(body, MAX_BODY_CHARS),
        Some(_) => return Err("`body` must be a string.".to_owned()),
    };
    Ok(Note { title, body })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn notes_are_cleaned_and_capped() {
        let note = parse(&json!({"title": "  Half\tway\ndone ", "body": "line1\nline2\u{7}x"}))
            .expect("valid");
        assert_eq!(note.title, "Half way done");
        assert_eq!(note.body, "line1 line2 x");
        let long = "가".repeat(1000);
        let note = parse(&json!({"title": long.clone(), "body": long})).expect("valid");
        assert_eq!(note.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(note.body.chars().count(), MAX_BODY_CHARS);
        assert!(note.title.ends_with('…'));
    }

    #[test]
    fn the_title_is_required_and_the_body_is_optional() {
        assert!(parse(&json!({})).is_err());
        assert!(parse(&json!({"title": "  "})).is_err());
        assert!(parse(&json!({"title": 3})).is_err());
        assert!(parse(&json!({"title": "x", "body": 3})).is_err());
        assert_eq!(parse(&json!({"title": "x"})).expect("valid").body, "");
    }

    #[test]
    fn notes_are_spaced_and_counted() {
        let start = Instant::now();
        let mut limiter = Limiter::default();
        assert!(limiter.admit(start).is_ok());
        assert!(limiter.admit(start + Duration::from_secs(1)).is_err());
        assert!(limiter.admit(start + MIN_GAP).is_ok());
        let mut at = start + MIN_GAP;
        for _ in 2..MAX_PER_RUN {
            at += MIN_GAP;
            assert!(limiter.admit(at).is_ok());
        }
        at += MIN_GAP;
        let refused = limiter.admit(at).expect_err("over the cap");
        assert!(refused.contains("at most"));
    }
}
