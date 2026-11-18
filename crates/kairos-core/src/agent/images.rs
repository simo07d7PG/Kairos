//! Keeps the number of images in a task's history bounded.
//!
//! Every image stays in the conversation and is sent again on each request,
//! so a long screen task would grow without limit. Once more than `max`
//! images are present, the oldest are replaced by a short note until half
//! remain. Cutting in batches leaves the conversation unchanged between
//! cuts, so the prompt cache keeps hitting; each cut costs one cache write.

use kairos_llm::{Message, Role};
use serde_json::{Value, json};

pub(super) const PLACEHOLDER: &str = "[An image was here. It was removed to keep the conversation \
small; take a new screenshot or view the file again if you need it.]";

/// Replaces the oldest images once more than `max` remain, leaving
/// `max / 2`. Returns the indices of the messages that changed.
pub(super) fn limit(messages: &mut [Message], max: usize) -> Vec<usize> {
    let total: usize = messages.iter().map(count).sum();
    if total <= max {
        return Vec::new();
    }
    let mut remove = total - (max / 2).max(1);
    let mut changed = Vec::new();
    for (index, message) in messages.iter_mut().enumerate() {
        if remove == 0 {
            break;
        }
        if message.role != Role::User {
            continue;
        }
        let before = remove;
        for block in &mut message.content {
            replace(&mut block.0, &mut remove);
        }
        if remove < before {
            changed.push(index);
        }
    }
    changed
}

/// Removes thinking blocks made invalid by changes to the given messages.
///
/// A thinking block is bound to everything before it (from the latest
/// compaction block on, when there is one), so an edit invalidates every
/// later block. Removing that trailing run keeps the rest valid and lets
/// new thinking chain on from the last block that is still intact.
pub(super) fn drop_stale_thinking(messages: &mut [Message], changed: &[usize]) {
    let compaction =
        messages.iter().rposition(|m| m.content.iter().any(|b| b.kind() == "compaction"));
    let Some(&first) = changed.iter().find(|&&index| compaction.is_none_or(|c| index > c)) else {
        return;
    };
    let is_thinking = |kind: &str| matches!(kind, "thinking" | "redacted_thinking");
    for message in &mut messages[first + 1..] {
        // A message of only thinking cannot be left empty; the API drops
        // such blocks itself under `drop_block`.
        if message.role == Role::Assistant && message.content.iter().any(|b| !is_thinking(b.kind()))
        {
            message.content.retain(|block| !is_thinking(block.kind()));
        }
    }
}

fn is_image(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("image")
}

fn nested(value: &Value) -> &[Value] {
    match (value.get("type").and_then(Value::as_str), value.get("content")) {
        (Some("tool_result"), Some(Value::Array(items))) => items,
        _ => &[],
    }
}

fn count(message: &Message) -> usize {
    if message.role != Role::User {
        return 0;
    }
    message
        .content
        .iter()
        .map(|block| {
            usize::from(is_image(&block.0))
                + nested(&block.0).iter().filter(|item| is_image(item)).count()
        })
        .sum()
}

fn replace(value: &mut Value, remove: &mut usize) {
    if *remove == 0 {
        return;
    }
    if is_image(value) {
        *value = json!({"type": "text", "text": PLACEHOLDER});
        *remove -= 1;
        return;
    }
    if value.get("type").and_then(Value::as_str) == Some("tool_result")
        && let Some(Value::Array(items)) = value.get_mut("content")
    {
        for item in items {
            replace(item, remove);
        }
    }
}

#[cfg(test)]
mod tests {
    use kairos_llm::Block;

    use super::*;

    fn image() -> Value {
        Block::png_image("AAAA".to_owned())
    }

    fn shot(id: &str) -> Message {
        Message::user(vec![Block::tool_result_content(id, json!([image()]), false)])
    }

    fn assistant(thinking: &str) -> Message {
        Message::assistant(vec![
            Block(json!({"type": "thinking", "thinking": thinking, "signature": "s"})),
            Block(json!({"type": "tool_use", "id": "t", "name": "screenshot", "input": {}})),
        ])
    }

    #[test]
    fn cuts_to_half_only_past_the_limit() {
        let mut messages: Vec<Message> = (0..4).map(|i| shot(&i.to_string())).collect();
        assert!(limit(&mut messages, 4).is_empty());
        messages.push(shot("4"));
        assert_eq!(limit(&mut messages, 4), [0, 1, 2]);
        let total: usize = messages.iter().map(count).sum();
        assert_eq!(total, 2);
        assert_eq!(messages[0].content[0].0["content"][0]["text"], PLACEHOLDER);
        assert_eq!(messages[4].content[0].0["content"][0]["type"], "image");
    }

    #[test]
    fn top_level_and_mixed_images_count() {
        let mut messages = vec![
            Message::user(vec![Block(image()), Block::text("look")]),
            Message::user(vec![Block::tool_result_content(
                "m",
                json!([{"type": "text", "text": "Image /memories/a.png:"}, image()]),
                false,
            )]),
            Message::assistant(vec![Block(image())]),
            shot("s"),
        ];
        assert_eq!(limit(&mut messages, 2), [0, 1]);
        assert_eq!(messages[0].content[0].0["text"], PLACEHOLDER);
        assert_eq!(messages[1].content[0].0["content"][0]["text"], "Image /memories/a.png:");
        assert_eq!(messages[2].content[0].0["type"], "image", "assistant content is left alone");
    }

    #[test]
    fn thinking_after_the_first_edit_is_dropped() {
        let mut messages =
            vec![Message::user_text("go"), assistant("a"), shot("1"), assistant("b"), shot("2")];
        drop_stale_thinking(&mut messages, &[2]);
        assert_eq!(messages[1].content[0].kind(), "thinking", "before the edit: still valid");
        assert_eq!(messages[3].content.len(), 1);
        assert_eq!(messages[3].content[0].kind(), "tool_use");
    }

    #[test]
    fn edits_before_a_compaction_block_leave_thinking_alone() {
        let mut compacted = assistant("b");
        compacted.content.insert(0, Block(json!({"type": "compaction", "content": "summary"})));
        let mut messages = vec![shot("1"), compacted, shot("2"), assistant("c")];
        drop_stale_thinking(&mut messages, &[0]);
        assert_eq!(messages[1].content[1].kind(), "thinking");
        assert_eq!(messages[3].content[0].kind(), "thinking");
        drop_stale_thinking(&mut messages, &[0, 2]);
        assert_eq!(messages[1].content[1].kind(), "thinking");
        assert_eq!(messages[3].content[0].kind(), "tool_use");
    }
}
