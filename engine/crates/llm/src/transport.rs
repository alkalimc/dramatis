//! Bytes in, bytes out. Everything protocol-shaped happens above this trait, so a test
//! can use [`MemoryTransport`] without a network stack or credential store.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Mutex;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    /// Includes the authentication header; never printed.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field(
                "headers",
                &self.headers.iter().map(|h| &h.0).collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.len())
            .finish()
    }
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Seconds from a `Retry-After` header, when it carries a plain number.
    pub retry_after: Option<u64>,
}

pub type Chunks = BoxStream<'static, Result<Vec<u8>>>;

pub struct StreamResponse {
    pub status: u16,
    pub chunks: Chunks,
    /// As in [`HttpResponse`].
    pub retry_after: Option<u64>,
}

#[async_trait]
pub trait Transport: Send + Sync {
    /// The whole reply. An error status is a reply, not an `Err`.
    async fn send(&self, req: HttpRequest) -> Result<HttpResponse>;
    /// The reply as it arrives.
    async fn open(&self, req: HttpRequest) -> Result<StreamResponse>;
}

/// A canned reply: status plus the body, split into the chunks a stream delivers.
#[derive(Debug, Clone)]
pub struct Canned {
    pub status: u16,
    pub chunks: Vec<Vec<u8>>,
    pub retry_after: Option<u64>,
}

impl Canned {
    pub fn ok(body: impl AsRef<[u8]>) -> Self {
        Self {
            status: 200,
            chunks: vec![body.as_ref().to_vec()],
            retry_after: None,
        }
    }

    pub fn status(status: u16, body: impl AsRef<[u8]>) -> Self {
        Self {
            status,
            chunks: vec![body.as_ref().to_vec()],
            retry_after: None,
        }
    }

    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after = Some(secs);
        self
    }

    /// A stream cut into pieces of `size` bytes, to exercise events split across chunks.
    pub fn chunked(body: impl AsRef<[u8]>, size: usize) -> Self {
        Self {
            status: 200,
            chunks: body
                .as_ref()
                .chunks(size.max(1))
                .map(<[u8]>::to_vec)
                .collect(),
            retry_after: None,
        }
    }
}

/// Replays canned replies in order and records what was sent. For tests, here and in
/// the crates that call this one.
#[derive(Debug, Default)]
pub struct MemoryTransport {
    replies: Mutex<VecDeque<Result<Canned>>>,
    sent: Mutex<Vec<HttpRequest>>,
}

impl MemoryTransport {
    pub fn new(replies: impl IntoIterator<Item = Result<Canned>>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            sent: Mutex::default(),
        }
    }

    pub fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn next(&self, req: HttpRequest) -> Result<Canned> {
        self.sent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req);
        self.replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| Err(Error::Transport("no canned reply left".into())))
    }
}

#[async_trait]
impl Transport for MemoryTransport {
    async fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
        let c = self.next(req)?;
        Ok(HttpResponse {
            status: c.status,
            body: c.chunks.concat(),
            retry_after: c.retry_after,
        })
    }

    async fn open(&self, req: HttpRequest) -> Result<StreamResponse> {
        let c = self.next(req)?;
        Ok(StreamResponse {
            status: c.status,
            chunks: futures::stream::iter(c.chunks.into_iter().map(Ok)).boxed(),
            retry_after: c.retry_after,
        })
    }
}
