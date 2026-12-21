//! Client for the Saarlet API (originally modelled on OpenAI's chat-completions convention).
//!
//! - [`discovery`]: which Saarlet node to talk to.
//! - [`Client`]: `/health`, `/v1/models` and streamed chat completions.
//! - [`ThinkSplitter`]: separates a reasoning model's `<think>…</think>` text from its answer.

pub mod client;
pub mod discovery;
pub mod sse;
pub mod think;

pub use client::{
    ApiError, ChatEvent, ChatRequest, ChatStream, Client, Health, Message, Model, Role, ToolCall, ToolSpec, Usage,
};
pub use discovery::{Node, NodeSource, Places};
pub use think::{Piece, ThinkSplitter};
