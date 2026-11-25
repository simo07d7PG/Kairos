use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    /// An operator note inside the conversation, for models that accept one.
    System,
}

/// One content block, kept as the raw JSON object the API uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Block(pub Value);

impl Block {
    pub fn text(text: impl Into<String>) -> Self {
        Self(json!({ "type": "text", "text": text.into() }))
    }

    pub fn tool_result(tool_use_id: &str, content: impl Into<String>, is_error: bool) -> Self {
        Self::tool_result_content(tool_use_id, Value::String(content.into()), is_error)
    }

    /// A tool result whose `content` is a string or an array of content
    /// blocks (e.g. text and images).
    pub fn tool_result_content(tool_use_id: &str, content: Value, is_error: bool) -> Self {
        let mut block = json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": content,
        });
        if is_error {
            block["is_error"] = Value::Bool(true);
        }
        Self(block)
    }

    /// A base64 PNG image content block.
    pub fn png_image(base64: String) -> Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": base64}})
    }

    /// Sets a top-level field, e.g. `toolset_name` on a tool result.
    pub fn with(mut self, field: &str, value: impl Into<Value>) -> Self {
        if let Some(object) = self.0.as_object_mut() {
            object.insert(field.to_owned(), value.into());
        }
        self
    }

    /// The block's `type`, or an empty string if it has none.
    pub fn kind(&self) -> &str {
        self.0.get("type").and_then(Value::as_str).unwrap_or("")
    }

    /// Text of a `text` block.
    pub fn as_text(&self) -> Option<&str> {
        (self.kind() == "text").then(|| self.0.get("text").and_then(Value::as_str)).flatten()
    }

    /// Text of a `thinking` block (empty when the display is omitted).
    pub fn as_thinking(&self) -> Option<&str> {
        (self.kind() == "thinking")
            .then(|| self.0.get("thinking").and_then(Value::as_str))
            .flatten()
    }

    /// A client `tool_use` block.
    pub fn as_tool_use(&self) -> Option<ToolUse<'_>> {
        if self.kind() != "tool_use" {
            return None;
        }
        Some(ToolUse {
            id: self.0.get("id")?.as_str()?,
            name: self.0.get("name")?.as_str()?,
            input: self.0.get("input").unwrap_or(&Value::Null),
            toolset: self.0.get("toolset_name").and_then(Value::as_str),
        })
    }
}

/// A tool call Claude asked the client to run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolUse<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub input: &'a Value,
    /// Set for members of a toolset, e.g. `computer`.
    pub toolset: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(deserialize_with = "blocks_or_text")]
    pub content: Vec<Block>,
}

impl Serialize for Message {
    /// A system message is sent as plain text, the way the API documents it.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut message = serializer.serialize_struct("Message", 2)?;
        message.serialize_field("role", &self.role)?;
        let text: Option<String> = (self.role == Role::System
            && self.content.iter().all(|block| block.as_text().is_some()))
        .then(|| self.content.iter().filter_map(Block::as_text).collect::<Vec<_>>().join("\n"));
        match text {
            Some(text) => message.serialize_field("content", &text)?,
            None => message.serialize_field("content", &self.content)?,
        }
        message.end()
    }
}

fn blocks_or_text<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Block>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Content {
        Text(String),
        Blocks(Vec<Block>),
    }
    Ok(match Content::deserialize(deserializer)? {
        Content::Text(text) => vec![Block::text(text)],
        Content::Blocks(blocks) => blocks,
    })
}

impl Message {
    pub fn user(content: Vec<Block>) -> Self {
        Self { role: Role::User, content }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self::user(vec![Block::text(text)])
    }

    pub fn assistant(content: Vec<Block>) -> Self {
        Self { role: Role::Assistant, content }
    }

    pub fn system_text(text: impl Into<String>) -> Self {
        Self { role: Role::System, content: vec![Block::text(text)] }
    }
}

/// Body of `POST /v1/messages`. Always sent with `stream: true`.
#[derive(Debug, Clone, Serialize)]
pub struct MessageRequest {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub system: Vec<Block>,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_management: Option<Value>,
    /// Beta feature IDs, sent in the `anthropic-beta` header.
    #[serde(skip)]
    pub betas: Vec<String>,
}

impl MessageRequest {
    pub fn new(model: impl Into<String>, max_tokens: u32, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            max_tokens,
            system: Vec::new(),
            messages,
            tools: Vec::new(),
            thinking: None,
            output_config: None,
            cache_control: None,
            fallbacks: None,
            context_management: None,
            betas: Vec::new(),
        }
    }
}

/// Token counts for one response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
}

impl Usage {
    pub fn from_json(value: &Value) -> Self {
        let field = |name: &str| value.get(name).and_then(Value::as_u64).unwrap_or(0);
        Self {
            input_tokens: field("input_tokens"),
            output_tokens: field("output_tokens"),
            cache_creation_input_tokens: field("cache_creation_input_tokens"),
            cache_read_input_tokens: field("cache_read_input_tokens"),
        }
    }
}

/// A complete assistant response, accumulated from the stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Response {
    pub id: String,
    /// Model that produced the message (differs from the requested one
    /// after a server-side fallback).
    pub model: String,
    pub content: Vec<Block>,
    pub stop_reason: Option<String>,
    pub stop_details: Option<Value>,
    /// Raw `usage` object, merged across stream events.
    pub usage: Map<String, Value>,
    /// Tool inputs that were not valid JSON, keyed by `tool_use` id. The
    /// matching block carries an empty input object.
    pub invalid_tool_inputs: HashMap<String, String>,
}

impl Response {
    pub fn usage(&self) -> Usage {
        Usage::from_json(&Value::Object(self.usage.clone()))
    }

    /// Index of the last `fallback` block. Content before it came from a
    /// model that declined and is not part of the answer.
    fn answer_start(&self) -> usize {
        self.content.iter().rposition(|block| block.kind() == "fallback").map_or(0, |i| i + 1)
    }

    /// Blocks that make up the answer, after any fallback boundary.
    pub fn answer(&self) -> &[Block] {
        &self.content[self.answer_start()..]
    }

    /// Concatenated text of the answer.
    pub fn answer_text(&self) -> String {
        self.answer().iter().filter_map(Block::as_text).collect::<Vec<_>>().join("")
    }

    /// Client tool calls in the answer.
    pub fn tool_uses(&self) -> Vec<ToolUse<'_>> {
        self.answer().iter().filter_map(Block::as_tool_use).collect()
    }

    /// Content to append to the conversation for the next request.
    ///
    /// Before a fallback boundary only `text` blocks are kept: thinking and
    /// tool calls from the declined model must not be sent back, while the
    /// `fallback` block itself has to stay where it appeared.
    pub fn content_for_history(&self) -> Vec<Block> {
        let start = self.answer_start();
        self.content
            .iter()
            .enumerate()
            .filter(|(index, block)| *index >= start || matches!(block.kind(), "text" | "fallback"))
            .map(|(_, block)| block.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(blocks: Vec<Value>) -> Response {
        Response { content: blocks.into_iter().map(Block).collect(), ..Response::default() }
    }

    #[test]
    fn block_accessors() {
        let block = Block(
            json!({"type": "tool_use", "id": "t1", "name": "shell", "input": {"command": "ls"}}),
        );
        let tool = block.as_tool_use().expect("tool use");
        assert_eq!((tool.id, tool.name, tool.toolset), ("t1", "shell", None));
        assert_eq!(tool.input["command"], "ls");
        let member = Block(
            json!({"type": "tool_use", "id": "t2", "name": "screenshot", "toolset_name": "computer", "input": {}}),
        );
        assert_eq!(member.as_tool_use().expect("member").toolset, Some("computer"));
        let image =
            Block::tool_result_content("t2", json!([Block::png_image("AAAA".into())]), false)
                .with("toolset_name", "computer");
        assert_eq!(image.0["toolset_name"], "computer");
        assert_eq!(image.0["content"][0]["source"]["media_type"], "image/png");
        assert_eq!(Block::text("hi").as_text(), Some("hi"));
        assert_eq!(Block::text("hi").as_tool_use(), None);

        let result = Block::tool_result("t1", "boom", true);
        assert_eq!(result.0["is_error"], true);
        assert!(Block::tool_result("t1", "ok", false).0.get("is_error").is_none());
    }

    #[test]
    fn no_fallback_keeps_everything() {
        let r = response(vec![
            json!({"type": "thinking", "thinking": "", "signature": "s"}),
            json!({"type": "text", "text": "Hello"}),
            json!({"type": "tool_use", "id": "a", "name": "shell", "input": {}}),
        ]);
        assert_eq!(r.content_for_history().len(), 3);
        assert_eq!(r.tool_uses().len(), 1);
        assert_eq!(r.answer_text(), "Hello");
    }

    #[test]
    fn fallback_boundary_drops_declined_thinking_and_tools() {
        let r = response(vec![
            json!({"type": "thinking", "thinking": "", "signature": "s1"}),
            json!({"type": "text", "text": "partial "}),
            json!({"type": "tool_use", "id": "declined", "name": "shell", "input": {}}),
            json!({"type": "fallback", "from": {"model": "a"}, "to": {"model": "b"}}),
            json!({"type": "thinking", "thinking": "", "signature": "s2"}),
            json!({"type": "text", "text": "answer"}),
            json!({"type": "tool_use", "id": "kept", "name": "shell", "input": {}}),
        ]);

        let kinds: Vec<_> = r.content_for_history().iter().map(|b| b.kind().to_owned()).collect();
        assert_eq!(kinds, ["text", "fallback", "thinking", "text", "tool_use"]);
        let ids: Vec<_> = r.tool_uses().iter().map(|tool| tool.id).collect();
        assert_eq!(ids, ["kept"]);
        assert_eq!(r.answer_text(), "answer");
    }

    #[test]
    fn request_serializes_only_set_fields() {
        let mut request = MessageRequest::new("m", 100, vec![Message::user_text("hi")]);
        request.betas.push("beta-1".into());
        let value = serde_json::to_value(&request).expect("serializable");
        assert_eq!(value["model"], "m");
        assert_eq!(value["messages"][0]["role"], "user");
        for absent in ["system", "tools", "thinking", "output_config", "fallbacks", "betas"] {
            assert!(value.get(absent).is_none(), "{absent} should be omitted");
        }
    }
}
