//! One internal interface over the external LLM API protocols.
//!
//! Callers build a protocol-neutral [`Request`] and call [`Llm::complete`] or
//! [`Llm::stream`]; the adapters for OpenAI chat, OpenAI responses and Anthropic messages
//! live in `render` (request side, including each protocol's cache policy) and
//! `decode` (reply side). A new protocol is one more arm in each, nothing else.
//!
//! The product calls through `model::Client`, which binds profiles and credentials.
//! The `model-service` host owns HTTP, proxy settings and the system keychain.
//! This crate depends on no other workspace crate.

mod client;
mod decode;
mod error;
mod render;
mod stream;
pub mod transport;
mod types;

pub use client::{EventStream, Llm, Retry};
pub use error::{Error, Result};
pub use transport::{Canned, MemoryTransport, Transport};
pub use types::*;

#[cfg(test)]
mod protocols;
