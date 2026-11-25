//! Keeps every request under the API's size and page limits.
//!
//! Images and PDF documents stay in the conversation and are sent again with every request, so
//! what this run read, what earlier runs of the conversation read and what the owner attached
//! all add up. The API refuses a request over 32 MB or with more than 600 PDF pages, and since
//! nothing ever leaves the history by itself, one refused request would refuse every later one.
//! So the harness counts what the history already carries before a document is added (`read_file`
//! falls back to extracted text when it would not fit), and when the total is over anyway (an
//! attachment arrived, or an old conversation is continued) the oldest images and documents are
//! replaced by short notes until it fits, the way `images` trims screenshots.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use base64::Engine;
use kairos_llm::{Message, Role};
use kairos_tools::reader;
use serde_json::{Value, json};

/// Base64 characters of images and documents one request may carry. The API takes 32 MB per
/// request; the rest is room for text, tool definitions and the system prompt.
pub(super) const MAX_BYTES: usize = 24_000_000;
/// PDF pages one request may carry. The API takes 600 (100 on 200k-context models, which Kairos
/// does not serve).
pub(super) const MAX_PAGES: u32 = 500;

pub(super) const DOCUMENT_PLACEHOLDER: &str = "[A PDF document was here. It was removed to keep \
the request under the API's size limit; read the file again with read_file if you need it.]";

/// What the images and documents of a conversation add to a request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Usage {
    /// Base64 characters.
    pub bytes: usize,
    /// PDF pages.
    pub pages: u32,
}

impl Usage {
    pub(super) fn plus(self, other: Usage) -> Usage {
        Usage { bytes: self.bytes + other.bytes, pages: self.pages + other.pages }
    }

    pub(super) fn fits(self) -> bool {
        self.bytes <= MAX_BYTES && self.pages <= MAX_PAGES
    }
}

/// The media of one conversation as far as this run has measured it.
#[derive(Debug, Default)]
pub(super) struct Tracker {
    /// Everything in the history at the last measurement, plus what was added since.
    pub usage: Usage,
    /// Page counts of documents already seen, by a hash of their data, so a long conversation
    /// does not parse the same PDF on every turn.
    pages: HashMap<u64, u32>,
}

impl Tracker {
    /// Counts what `messages` carry now.
    pub(super) fn measure(&mut self, messages: &[Message]) {
        let mut usage = Usage::default();
        for message in messages.iter().filter(|m| m.role == Role::User) {
            for block in &message.content {
                for item in media_of(&block.0) {
                    usage = usage.plus(self.usage_of(item));
                }
            }
        }
        self.usage = usage;
    }

    /// Whether `added` still fits next to what is counted.
    pub(super) fn has_room(&self, added: Usage) -> bool {
        self.usage.plus(added).fits()
    }

    pub(super) fn add(&mut self, added: Usage) {
        self.usage = self.usage.plus(added);
    }

    fn usage_of(&mut self, item: &Value) -> Usage {
        let Some(data) = item["source"]["data"].as_str() else { return Usage::default() };
        let pages = if is_pdf(item) {
            let mut hasher = DefaultHasher::new();
            data.hash(&mut hasher);
            *self.pages.entry(hasher.finish()).or_insert_with(|| pdf_pages(data))
        } else {
            0
        };
        Usage { bytes: data.len(), pages }
    }
}

fn is_pdf(item: &Value) -> bool {
    item["type"] == "document" && item["source"]["media_type"] == "application/pdf"
}

fn is_media(item: &Value) -> bool {
    matches!(item["type"].as_str(), Some("image" | "document"))
}

/// Pages of a base64 PDF; one when it cannot be read, so it still counts.
fn pdf_pages(data: &str) -> u32 {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()
        .and_then(|bytes| reader::pdf_page_count(&bytes))
        .unwrap_or(1)
}

/// The images and documents of a user content block: the block itself, or what a tool result holds.
fn media_of(block: &Value) -> Vec<&Value> {
    if is_media(block) {
        return vec![block];
    }
    match (block["type"].as_str(), block.get("content")) {
        (Some("tool_result"), Some(Value::Array(items))) => {
            items.iter().filter(|item| is_media(item)).collect()
        }
        _ => Vec::new(),
    }
}

/// Replaces the oldest images and documents until the history fits the request limits again.
/// Returns the indices of the messages that changed.
pub(super) fn limit(messages: &mut [Message], tracker: &mut Tracker) -> Vec<usize> {
    tracker.measure(messages);
    let mut changed = Vec::new();
    for (index, message) in messages.iter_mut().enumerate() {
        if tracker.usage.fits() {
            break;
        }
        if message.role != Role::User {
            continue;
        }
        let mut touched = false;
        for block in &mut message.content {
            if tracker.usage.fits() {
                break;
            }
            if is_media(&block.0) {
                touched |= replace(&mut block.0, tracker);
            } else if block.kind() == "tool_result"
                && let Some(Value::Array(items)) = block.0.get_mut("content")
            {
                for item in items.iter_mut().filter(|item| is_media(item)) {
                    if tracker.usage.fits() {
                        break;
                    }
                    touched |= replace(item, tracker);
                }
            }
        }
        if touched {
            changed.push(index);
        }
    }
    changed
}

/// Swaps one image or document for its note and takes it off the count.
fn replace(item: &mut Value, tracker: &mut Tracker) -> bool {
    // Only a document over the page limit needs to go when the bytes fit.
    if tracker.usage.bytes <= MAX_BYTES && !is_pdf(item) {
        return false;
    }
    let usage = tracker.usage_of(item);
    let note = if item["type"] == "image" {
        super::images::PLACEHOLDER.to_owned()
    } else {
        match item["title"].as_str() {
            Some(title) => {
                DOCUMENT_PLACEHOLDER.replacen("A PDF document", &format!("The PDF {title}"), 1)
            }
            None => DOCUMENT_PLACEHOLDER.to_owned(),
        }
    };
    *item = json!({"type": "text", "text": note});
    tracker.usage = Usage {
        bytes: tracker.usage.bytes.saturating_sub(usage.bytes),
        pages: tracker.usage.pages.saturating_sub(usage.pages),
    };
    true
}

#[cfg(test)]
mod tests {
    use kairos_llm::Block;
    use kairos_tools::fixtures::{self, PdfFont};

    use super::*;

    fn document(title: &str, pages: usize, padding: usize) -> Value {
        let text: Vec<Vec<String>> = (1..=pages).map(|n| vec![format!("page {n}")]).collect();
        let mut pdf = fixtures::pdf(&text, PdfFont::Latin);
        // Bytes after %%EOF are ignored by readers; they make the document as large as needed.
        pdf.extend(std::iter::repeat_n(b' ', padding));
        let data = base64::engine::general_purpose::STANDARD.encode(&pdf);
        json!({"type": "document", "title": title,
               "source": {"type": "base64", "media_type": "application/pdf", "data": data}})
    }

    fn image(bytes: usize) -> Value {
        Block::png_image("A".repeat(bytes))
    }

    #[test]
    fn the_history_is_measured_top_level_and_inside_tool_results() {
        let messages = vec![
            Message::user(vec![Block::text("see"), Block(document("a.pdf", 3, 0))]),
            Message::assistant(vec![Block(image(999))]),
            Message::user(vec![Block::tool_result_content(
                "t",
                json!([{"type": "text", "text": "File"}, document("b.pdf", 2, 0), image(40)]),
                false,
            )]),
        ];
        let mut tracker = Tracker::default();
        tracker.measure(&messages);
        assert_eq!(tracker.usage.pages, 5);
        let expected = messages[0].content[1].0["source"]["data"].as_str().expect("data").len()
            + messages[2].content[0].0["content"][1]["source"]["data"].as_str().expect("d").len()
            + 40;
        assert_eq!(tracker.usage.bytes, expected, "assistant content is not counted");
        assert!(tracker.has_room(Usage { bytes: 1000, pages: 10 }));
        assert!(!tracker.has_room(Usage { bytes: 0, pages: MAX_PAGES }));
    }

    #[test]
    fn the_oldest_media_go_first_until_the_request_fits() {
        let big = MAX_BYTES / 3;
        let mut messages = vec![
            Message::user(vec![Block::text("one"), Block(image(big))]),
            Message::assistant(vec![Block::text("ok")]),
            Message::user(vec![Block::tool_result_content(
                "t",
                json!([document("old.pdf", 1, big)]),
                false,
            )]),
            Message::assistant(vec![Block::text("ok")]),
            Message::user(vec![Block(image(big)), Block(image(big))]),
        ];
        let mut tracker = Tracker::default();
        assert_eq!(limit(&mut messages, &mut tracker), [0, 2]);
        assert!(tracker.usage.fits());
        assert_eq!(messages[0].content[1].as_text(), Some(super::super::images::PLACEHOLDER));
        let note = messages[2].content[0].0["content"][0]["text"].as_str().expect("note");
        assert!(note.starts_with("[The PDF old.pdf was here"), "{note}");
        assert_eq!(messages[4].content[0].kind(), "image", "the newest stay");
        // Nothing more to do: the history is left alone.
        assert!(limit(&mut messages, &mut tracker).is_empty());
    }

    #[test]
    fn too_many_pages_removes_documents_only() {
        let mut messages = vec![
            Message::user(vec![Block(image(10)), Block(document("a.pdf", 300, 0))]),
            Message::user(vec![Block(document("b.pdf", 300, 0))]),
        ];
        let mut tracker = Tracker::default();
        assert_eq!(limit(&mut messages, &mut tracker), [0]);
        assert_eq!(messages[0].content[0].kind(), "image");
        assert_eq!(messages[0].content[1].kind(), "text");
        assert_eq!(messages[1].content[0].kind(), "document");
        assert_eq!(tracker.usage.pages, 300);
    }
}
