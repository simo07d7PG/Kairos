//! The `update_plan` tool: a short checklist Claude keeps for multi-step work.
//!
//! Each call replaces the whole list. Nothing outside the task changes, so
//! no approval is needed; the host shows the list to the user.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const MAX_STEPS: usize = 20;
const MAX_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
}

impl PlanStatus {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "done" => Some(Self::Done),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: PlanStatus,
}

/// Reads the tool input into a plan, or says what is wrong with it.
pub(super) fn parse(input: &Value) -> Result<Vec<PlanStep>, String> {
    let steps = input
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("`steps` must be an array of {text, status} objects.")?;
    if steps.len() > MAX_STEPS {
        return Err(format!("A plan has at most {MAX_STEPS} steps; merge smaller ones."));
    }
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let number = index + 1;
            let text = step
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| format!("Step {number} needs a non-empty `text`."))?;
            let status = step
                .get("status")
                .and_then(Value::as_str)
                .and_then(PlanStatus::parse)
                .ok_or_else(|| {
                    format!(
                        "Step {number} needs `status` to be pending, in_progress, done or skipped."
                    )
                })?;
            Ok(PlanStep { text: text.chars().take(MAX_TEXT_CHARS).collect(), status })
        })
        .collect()
}

/// What Claude is told after an update.
pub(super) fn acknowledge(steps: &[PlanStep]) -> String {
    let finished =
        steps.iter().filter(|s| matches!(s.status, PlanStatus::Done | PlanStatus::Skipped)).count();
    let current = steps.iter().filter(|s| s.status == PlanStatus::InProgress).count();
    let mut message = format!("Plan updated: {finished} of {} steps finished.", steps.len());
    if current > 1 {
        message.push_str(" Keep exactly one step in progress.");
    }
    message
}

/// Short text for the step list, e.g. `2/5 done`.
pub(super) fn summary(steps: &[PlanStep]) -> String {
    let done = steps.iter().filter(|s| s.status == PlanStatus::Done).count();
    format!("{done}/{} done", steps.len())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_steps_and_trims_text() {
        let plan = parse(&json!({"steps": [
            {"text": "  Read the file ", "status": "done"},
            {"text": "Edit it", "status": "in_progress"},
            {"text": "Test", "status": "pending"},
            {"text": "Polish", "status": "skipped"},
        ]}))
        .expect("valid");
        assert_eq!(plan.len(), 4);
        assert_eq!(
            plan[0],
            PlanStep { text: "Read the file".to_owned(), status: PlanStatus::Done }
        );
        assert_eq!(plan[1].status, PlanStatus::InProgress);
        assert_eq!(acknowledge(&plan), "Plan updated: 2 of 4 steps finished.");
        assert_eq!(summary(&plan), "1/4 done");
    }

    #[test]
    fn rejects_malformed_input() {
        for bad in [
            json!({}),
            json!({"steps": "x"}),
            json!({"steps": [{"status": "done"}]}),
            json!({"steps": [{"text": " ", "status": "done"}]}),
            json!({"steps": [{"text": "a", "status": "finished"}]}),
            json!({"steps": [{"text": "a"}]}),
            json!({"steps": (0..=MAX_STEPS).map(|i| json!({"text": i.to_string(), "status": "pending"})).collect::<Vec<_>>()}),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        assert_eq!(parse(&json!({"steps": []})), Ok(Vec::new()));
    }

    #[test]
    fn warns_about_several_steps_in_progress() {
        let step = |status| PlanStep { text: "x".to_owned(), status };
        let plan = [step(PlanStatus::InProgress), step(PlanStatus::InProgress)];
        assert!(acknowledge(&plan).contains("exactly one"));
    }
}
