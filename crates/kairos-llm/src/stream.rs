//! Accumulates Messages API stream events into a [`Response`].

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::{
    error::LlmError,
    types::{Block, Response},
};

/// Progress reported while a response streams in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent<'a> {
    /// A content block started (`text`, `thinking`, `tool_use`, ...).
    BlockStart {
        kind: &'a str,
        name: Option<&'a str>,
    },
    TextDelta(&'a str),
    ThinkingDelta(&'a str),
    /// The request failed part-way and is being sent again; discard
    /// output shown since the last `Retrying`.
    Retrying {
        attempt: u32,
    },
}

#[derive(Debug, Default)]
pub(crate) struct Accumulator {
    response: Response,
    blocks: Vec<Option<Value>>,
    partial_json: HashMap<usize, String>,
    stopped: bool,
}

impl Accumulator {
    /// Applies one event. Returns an error for `error` events and for data
    /// that cannot be parsed.
    pub fn apply(
        &mut self,
        data: &str,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<(), LlmError> {
        let event: Value = serde_json::from_str(data)
            .map_err(|error| LlmError::Protocol(format!("bad event JSON: {error}")))?;
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");

        match kind {
            "message_start" => {
                let message = event.get("message").cloned().unwrap_or(Value::Null);
                self.response.id = str_field(&message, "id").to_owned();
                self.response.model = str_field(&message, "model").to_owned();
                if let Some(Value::Object(usage)) = message.get("usage") {
                    merge(&mut self.response.usage, usage);
                }
            }
            "content_block_start" => {
                let index = index(&event)?;
                let block = event.get("content_block").cloned().unwrap_or(Value::Null);
                on_event(StreamEvent::BlockStart {
                    kind: str_field(&block, "type"),
                    name: block.get("name").and_then(Value::as_str),
                });
                if self.blocks.len() <= index {
                    self.blocks.resize(index + 1, None);
                }
                self.blocks[index] = Some(block);
            }
            "content_block_delta" => {
                let index = index(&event)?;
                let delta = event.get("delta").cloned().unwrap_or(Value::Null);
                self.delta(index, &delta, on_event)?;
            }
            "content_block_stop" => {
                let index = index(&event)?;
                self.finish_block(index)?;
            }
            "message_delta" => {
                if let Some(delta) = event.get("delta") {
                    if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                        self.response.stop_reason = Some(reason.to_owned());
                    }
                    if let Some(details) = delta.get("stop_details").filter(|v| !v.is_null()) {
                        self.response.stop_details = Some(details.clone());
                    }
                }
                // Usage in message_delta is cumulative; later values win.
                if let Some(Value::Object(usage)) = event.get("usage") {
                    merge(&mut self.response.usage, usage);
                }
            }
            "message_stop" => self.stopped = true,
            "error" => {
                let error = event.get("error").cloned().unwrap_or(Value::Null);
                return Err(LlmError::Stream {
                    kind: str_field(&error, "type").to_owned(),
                    message: str_field(&error, "message").to_owned(),
                });
            }
            // `ping` and event types added after this client was written.
            _ => {}
        }
        Ok(())
    }

    fn delta(
        &mut self,
        index: usize,
        delta: &Value,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<(), LlmError> {
        let block = self
            .blocks
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or_else(|| LlmError::Protocol(format!("delta for unknown block {index}")))?;

        match str_field(delta, "type") {
            "text_delta" => {
                let text = str_field(delta, "text");
                append(block, "text", text);
                on_event(StreamEvent::TextDelta(text));
            }
            "thinking_delta" => {
                let text = str_field(delta, "thinking");
                append(block, "thinking", text);
                if !text.is_empty() {
                    on_event(StreamEvent::ThinkingDelta(text));
                }
            }
            "signature_delta" => append(block, "signature", str_field(delta, "signature")),
            "input_json_delta" => self
                .partial_json
                .entry(index)
                .or_default()
                .push_str(str_field(delta, "partial_json")),
            // A compaction summary arrives whole in one delta.
            "compaction_delta" => {
                let summary =
                    ["content", "summary", "text"].iter().find_map(|key| delta.get(*key)).cloned();
                if let (Some(summary), Some(object)) = (summary, block.as_object_mut()) {
                    object.insert("content".to_owned(), summary);
                }
            }
            "citations_delta" => {
                if let (Some(citation), Some(object)) =
                    (delta.get("citation"), block.as_object_mut())
                {
                    let list =
                        object.entry("citations").or_insert_with(|| Value::Array(Vec::new()));
                    if let Some(list) = list.as_array_mut() {
                        list.push(citation.clone());
                    }
                }
            }
            other => tracing::debug!(delta = other, "ignoring unknown delta type"),
        }
        Ok(())
    }

    fn finish_block(&mut self, index: usize) -> Result<(), LlmError> {
        let Some(json) = self.partial_json.remove(&index) else {
            return Ok(());
        };
        let block = self
            .blocks
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or_else(|| LlmError::Protocol(format!("stop for unknown block {index}")))?;

        let input = if json.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            match serde_json::from_str::<Value>(&json) {
                Ok(value @ Value::Object(_)) => value,
                _ => {
                    let id = str_field(block, "id").to_owned();
                    self.response.invalid_tool_inputs.insert(id, json);
                    Value::Object(Map::new())
                }
            }
        };
        if let Some(object) = block.as_object_mut() {
            object.insert("input".to_owned(), input);
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Response, LlmError> {
        if !self.stopped {
            return Err(LlmError::Protocol("stream ended before message_stop".to_owned()));
        }
        self.response.content = self.blocks.into_iter().flatten().map(Block).collect();
        Ok(self.response)
    }
}

fn str_field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or("")
}

fn index(event: &Value) -> Result<usize, LlmError> {
    event
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(|| LlmError::Protocol("content block event without index".to_owned()))
}

fn append(block: &mut Value, field: &str, text: &str) {
    if let Some(object) = block.as_object_mut() {
        let entry = object.entry(field).or_insert_with(|| Value::String(String::new()));
        if let Value::String(existing) = entry {
            existing.push_str(text);
        } else {
            *entry = Value::String(text.to_owned());
        }
    }
}

pub(crate) fn merge(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (key, value) in source {
        if !value.is_null() {
            target.insert(key.clone(), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[&str]) -> (Result<Response, LlmError>, Vec<String>) {
        let mut seen = Vec::new();
        let mut acc = Accumulator::default();
        for data in events {
            if let Err(error) = acc.apply(data, &mut |event| seen.push(format!("{event:?}"))) {
                return (Err(error), seen);
            }
        }
        (acc.finish(), seen)
    }

    // Sequence from the streaming docs: text followed by a tool call.
    const TOOL_STREAM: &[&str] = &[
        r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":472,"output_tokens":2},"content":[],"stop_reason":null}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        r#"{"type": "ping"}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Okay, "}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"checking."}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"get_weather","input":{}}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"location\":"}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" \"San Francisco, CA\"}"}}"#,
        r#"{"type":"content_block_stop","index":1}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":89}}"#,
        r#"{"type":"message_stop"}"#,
    ];

    #[test]
    fn accumulates_text_and_tool_use() {
        let (response, seen) = run(TOOL_STREAM);
        let response = response.expect("complete response");

        assert_eq!(response.id, "msg_1");
        assert_eq!(response.model, "claude-opus-5-5");
        assert_eq!(response.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(response.answer_text(), "Okay, checking.");
        let tools = response.tool_uses();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "get_weather");
        assert_eq!(tools[0].input["location"], "San Francisco, CA");

        let usage = response.usage();
        assert_eq!((usage.input_tokens, usage.output_tokens), (472, 89));
        assert!(seen.iter().any(|e| e.contains("TextDelta(\"checking.\")")));
        assert!(seen.iter().any(|e| e.contains("get_weather")));
    }

    #[test]
    fn keeps_thinking_signature_for_replay() {
        let (response, seen) = run(&[
            r#"{"type":"message_start","message":{"id":"m","model":"x","usage":{"input_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Step one."}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQB"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"abc"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = response.expect("complete response");
        assert_eq!(response.content[0].0["thinking"], "Step one.");
        assert_eq!(response.content[0].0["signature"], "EqQB");
        assert_eq!(response.content[1].0["data"], "abc");
        assert!(seen.iter().any(|e| e.contains("ThinkingDelta(\"Step one.\")")));
    }

    #[test]
    fn empty_and_invalid_tool_inputs() {
        let (response, _) = run(&[
            r#"{"type":"message_start","message":{"id":"m","model":"x"}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"t","input":{}}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"b","name":"t","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\": \"unterminated"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = response.expect("complete response");
        assert_eq!(response.content[0].0["input"], serde_json::json!({}));
        assert_eq!(response.content[1].0["input"], serde_json::json!({}));
        assert_eq!(
            response.invalid_tool_inputs.get("b").map(String::as_str),
            Some("{\"path\": \"unterminated")
        );
        assert!(!response.invalid_tool_inputs.contains_key("a"));
    }

    #[test]
    fn keeps_compaction_summaries() {
        let (response, _) = run(&[
            r#"{"type":"message_start","message":{"id":"m","model":"x"}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":null}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":"Summary so far."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Continuing."}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5,"iterations":[{"type":"compaction","input_tokens":180000,"output_tokens":3500},{"type":"message","input_tokens":2000,"output_tokens":5}]}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = response.expect("complete response");
        assert_eq!(
            response.content[0].0,
            serde_json::json!({"type": "compaction", "content": "Summary so far."})
        );
        assert_eq!(response.answer_text(), "Continuing.");
        // Every block, the compaction included, goes back into the history.
        assert_eq!(response.content_for_history().len(), 2);
        assert_eq!(response.usage["iterations"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn error_event_and_truncated_stream() {
        let (result, _) = run(&[
            r#"{"type":"message_start","message":{"id":"m","model":"x"}}"#,
            r#"{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}"#,
        ]);
        let error = result.expect_err("error event");
        assert!(error.is_retryable());
        assert!(error.to_string().contains("Overloaded"));

        let (result, _) = run(&[r#"{"type":"message_start","message":{"id":"m","model":"x"}}"#]);
        assert!(matches!(result, Err(LlmError::Protocol(_))));
    }

    #[test]
    fn unknown_events_and_refusal_details() {
        let (response, _) = run(&[
            r#"{"type":"message_start","message":{"id":"m","model":"x"}}"#,
            r#"{"type":"some_future_event","payload":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = response.expect("complete response");
        assert_eq!(response.stop_reason.as_deref(), Some("refusal"));
        assert_eq!(response.stop_details.expect("details")["category"], "cyber");
        assert!(response.content.is_empty());
    }
}
