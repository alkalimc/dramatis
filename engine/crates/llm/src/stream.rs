//! Incremental SSE framing and backpressure between the byte transport and
//! the protocol decoders. No network client or executor is required.

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;

use crate::decode::{Decoder, decode_body, whole_events};
use crate::error::{Error, Result};
use crate::transport::Chunks;
use crate::types::{Event, Protocol};

pub(crate) fn events(chunks: Chunks, protocol: Protocol) -> BoxStream<'static, Result<Event>> {
    let state = StreamState::new(chunks, protocol);
    futures::stream::try_unfold(Some(state), |state| async move {
        let Some(mut state) = state else {
            return Ok(None);
        };
        loop {
            if let Some(event) = state.pending.next() {
                // Drop the connection on Done. A provider may keep sending
                // heartbeats or leave the connection open indefinitely.
                let more = !matches!(event, Event::Done(_));
                return Ok(Some((event, more.then_some(state))));
            }
            state.pending = state.next_events().await?.into_iter();
        }
    })
    .boxed()
}

// Account for the entire event stream, including fragmented or unterminated
// events. A frame-only limit would still allow unbounded accumulated text.
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

struct StreamState {
    chunks: Chunks,
    chunk: Vec<u8>,
    offset: usize,
    remaining: usize,
    sse: Sse,
    decoder: Decoder,
    initial: Option<Protocol>,
    pending: std::vec::IntoIter<Event>,
    eof: bool,
}

impl StreamState {
    fn new(chunks: Chunks, protocol: Protocol) -> Self {
        Self {
            chunks,
            chunk: Vec::new(),
            offset: 0,
            remaining: MAX_STREAM_BYTES,
            sse: Sse::default(),
            decoder: Decoder::new(protocol),
            initial: Some(protocol),
            pending: std::vec::IntoIter::default(),
            eof: false,
        }
    }

    async fn read_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(chunk) = self.chunks.next().await.transpose()? else {
            return Ok(None);
        };
        self.remaining = self
            .remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| Error::Decode("event stream exceeds 64 MiB".into()))?;
        Ok(Some(chunk))
    }

    /// Decode at most one frame ahead. A malformed later frame must not erase
    /// valid output just because the transport batched both in the same chunk.
    async fn next_events(&mut self) -> Result<Vec<Event>> {
        loop {
            if self.eof {
                return self.decoder.finish_at_eof();
            }
            let mut rest = &self.chunk[self.offset..];
            let payload = self.sse.next_payload(&mut rest);
            self.offset = self.chunk.len() - rest.len();
            let payload = match payload {
                Some(bytes) => bytes,
                None => {
                    if let Some(mut chunk) = self.read_chunk().await? {
                        // A whole JSON object instead of SSE is possible only
                        // at the start, never after an event or a heartbeat.
                        if let Some(protocol) = self.initial {
                            let Some(first) = chunk.trim_ascii_start().first() else {
                                continue;
                            };
                            self.initial = None;
                            if *first == b'{' {
                                while let Some(rest) = self.read_chunk().await? {
                                    chunk.extend_from_slice(&rest);
                                }
                                return decode_body(protocol, &chunk).map(whole_events);
                            }
                        }
                        self.chunk = chunk;
                        self.offset = 0;
                        continue;
                    }
                    self.eof = true;
                    let Some(bytes) = self.sse.last_payload() else {
                        continue;
                    };
                    bytes
                }
            };
            match payload.trim_ascii() {
                b"" => continue, // Empty data is a heartbeat, never an EOF.
                b"[DONE]" => return self.decoder.finish(),
                bytes => {
                    let event: Value = serde_json::from_slice(bytes)
                        .map_err(|e| Error::Decode(format!("event is not JSON: {e}")))?;
                    return self.decoder.push(&event);
                }
            }
        }
    }
}

/// Incremental Server-Sent Events parser. Each byte is scanned once, even if a
/// large event spans many chunks. Only the current line and event are buffered.
#[derive(Debug, Default)]
pub struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    started: bool,
    skip_lf: bool,
}

impl Sse {
    pub fn push(&mut self, mut chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(payload) = self.next_payload(&mut chunk) {
            out.extend(Self::text(payload));
        }
        out
    }

    /// What is left when the body ends without a closing blank line.
    pub fn finish(&mut self) -> Vec<String> {
        self.last_payload()
            .and_then(Self::text)
            .into_iter()
            .collect()
    }

    // Keep the text-only public interface. The protocol client needs the actual
    // sentinel and strict UTF-8, so it consumes one raw payload at a time.
    fn text(payload: Vec<u8>) -> Option<String> {
        (payload != b"[DONE]").then(|| {
            String::from_utf8(payload)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
        })
    }

    fn next_payload(&mut self, chunk: &mut &[u8]) -> Option<Vec<u8>> {
        while !chunk.is_empty() {
            if std::mem::take(&mut self.skip_lf) && chunk[0] == b'\n' {
                *chunk = &chunk[1..];
                continue;
            }
            let Some(end) = chunk.iter().position(|b| matches!(b, b'\r' | b'\n')) else {
                self.line.extend_from_slice(chunk);
                *chunk = &[];
                break;
            };
            self.line.extend_from_slice(&chunk[..end]);
            self.skip_lf = chunk[end] == b'\r';
            *chunk = &chunk[end + 1..];
            if self.end_line()
                && let Some(payload) = self.dispatch()
            {
                return Some(payload);
            }
        }
        None
    }

    fn last_payload(&mut self) -> Option<Vec<u8>> {
        self.end_line();
        self.started = false;
        self.skip_lf = false;
        self.dispatch()
    }

    fn end_line(&mut self) -> bool {
        let mut line = self.line.as_slice();
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line);
        }
        let blank = line.is_empty();
        if let Some(data) = line.strip_prefix(b"data:") {
            self.data
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            self.data.push(b'\n');
        } else if line == b"data" {
            self.data.push(b'\n');
        }
        self.line.clear();
        blank
    }

    fn dispatch(&mut self) -> Option<Vec<u8>> {
        self.data.pop()?; // Strip the final line separator.
        Some(std::mem::take(&mut self.data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    #[tokio::test]
    async fn the_byte_budget_counts_incomplete_events_over_multiple_chunks() {
        let chunks = stream::iter([Ok(b"data: {".to_vec()), Ok(b"more".to_vec())]).boxed();
        let mut state = StreamState::new(chunks, Protocol::OpenAiChat);
        state.remaining = 10;
        let error = state.next_events().await.unwrap_err();
        assert!(matches!(error, Error::Decode(msg) if msg.contains("exceeds")));
    }

    #[tokio::test]
    async fn terminal_markers_finish_without_polling_the_transport_again() {
        let chunks = stream::iter([Ok(b"data: [DONE]\n\n".to_vec())])
            .chain(stream::poll_fn(|_| {
                panic!("read past the end of the stream")
            }))
            .boxed();
        let mut replies = events(chunks, Protocol::OpenAiChat);
        assert!(matches!(replies.next().await, Some(Ok(Event::Done(_)))));
        assert!(replies.next().await.is_none());
    }
}
