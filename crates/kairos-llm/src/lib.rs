//! Claude Messages API client.
//!
//! This crate is the only place that talks to the Claude API, so API
//! changes stay contained here. It speaks raw HTTP because there is no
//! official Rust SDK: requests are streamed over server-sent events,
//! retried on transient failures, and accumulated into a [`Response`].
//!
//! Content blocks are kept as raw JSON so that whatever the API returns
//! (thinking signatures, block types added later) can be sent back
//! unchanged on the next turn.

mod client;
mod error;
pub mod models;
pub mod pricing;
mod sse;
mod stream;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod types;

pub use client::{API_VERSION, Client, ClientOptions, DEFAULT_BASE_URL};
pub use error::LlmError;
pub use stream::StreamEvent;
pub use types::{Block, Message, MessageRequest, Response, Role, ToolUse, Usage};
