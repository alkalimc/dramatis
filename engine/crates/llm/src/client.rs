//! The one interface callers use: `complete`, `stream`, `models`, `speech`, `embed`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::decode::decode_body;
use crate::error::{Error, MAX_ERROR_BYTES, Result};
use crate::render::{Rendered, auth_headers, protocol_headers, render_for_send, to_bytes};
use crate::transport::{Chunks, HttpRequest, HttpResponse, Method, StreamResponse, Transport};
use crate::types::{Endpoint, Event, Protocol, Request, Response};

/// A stream ends in one complete response or a single failure.
pub type EventStream = BoxStream<'static, Result<Event>>;

/// Bounded retries with exponential backoff on rate limits, server errors and network
/// failures. Every other error is final.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    pub attempts: u32,
    pub base: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            attempts: 4,
            base: Duration::from_secs(2),
        }
    }
}

impl Retry {
    pub fn none() -> Self {
        Self {
            attempts: 1,
            base: Duration::ZERO,
        }
    }

    /// The endpoint's own hint when it gave one, else the backoff.
    fn wait(&self, failed: u32, e: &Error) -> Duration {
        match e {
            Error::RateLimited {
                retry_after: Some(n),
                ..
            } => Duration::from_secs(*n),
            _ => self.delay(failed),
        }
    }

    fn delay(&self, failed: u32) -> Duration {
        self.base
            .saturating_mul(2u32.saturating_pow(failed.saturating_sub(1)))
            .min(Duration::from_secs(60))
    }
}

#[derive(Clone)]
pub struct Llm {
    transport: Arc<dyn Transport>,
    retry: Retry,
}

impl Llm {
    pub fn new(transport: Arc<dyn Transport>, retry: Retry) -> Self {
        Self { transport, retry }
    }

    /// The same client for a single attempt: a test that asks "does it answer?" wants the
    /// first failure, not the fourth.
    pub fn once(&self) -> Self {
        Self {
            transport: self.transport.clone(),
            retry: Retry::none(),
        }
    }

    fn request(&self, ep: &Endpoint, r: Rendered) -> HttpRequest {
        let mut headers = r.headers;
        headers.extend(auth_headers(ep));
        HttpRequest {
            method: Method::Post,
            url: r.url,
            headers,
            body: r.body,
        }
    }

    /// Keep a copy only when the request could still be retried. A single attempt,
    /// including a probe, can hand its entire body to the transport without a copy.
    async fn attempt<T, F: Future<Output = Result<T>>>(
        &self,
        req: HttpRequest,
        send: impl Fn(HttpRequest) -> F,
    ) -> Result<T> {
        for failed in 1..self.retry.attempts {
            match send(req.clone()).await {
                Err(e) if e.retryable() => {
                    tokio::time::sleep(self.retry.wait(failed, &e)).await;
                }
                other => return other,
            }
        }
        send(req).await
    }

    async fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
        self.attempt(req, |request| async move {
            let r = self.transport.send(request).await?;
            if !(200..300).contains(&r.status) {
                return Err(Error::from_status(r.status, &r.body, r.retry_after));
            }
            Ok(r)
        })
        .await
    }

    async fn open(&self, req: HttpRequest) -> Result<Chunks> {
        self.attempt(req, |request| async move {
            let StreamResponse {
                status,
                mut chunks,
                retry_after,
            } = self.transport.open(request).await?;
            if (200..300).contains(&status) {
                return Ok(chunks);
            }
            // Only an error description is needed. A proxy can return an entire
            // HTML page or even keep streaming after the failing status.
            let mut body = Vec::new();
            while let Some(Ok(chunk)) = chunks.next().await {
                let take = chunk.len().min(MAX_ERROR_BYTES - body.len());
                body.extend_from_slice(&chunk[..take]);
                if body.len() == MAX_ERROR_BYTES {
                    break;
                }
            }
            Err(Error::from_status(status, &body, retry_after))
        })
        .await
    }

    /// One request, one whole reply.
    pub async fn complete(&self, ep: &Endpoint, req: &Request) -> Result<Response> {
        let resp = self
            .send(self.request(ep, render_for_send(ep, req, false)?))
            .await?;
        decode_body(ep.protocol, &resp.body)
    }

    /// One request, events as they arrive, ending in `Done`. Retries cover only the
    /// connection: once bytes flow, a failure is the caller's to handle. A request that
    /// carries an output schema is sent whole instead, on every wire: some proxies ignore
    /// the schema on a streamed request. The stream then holds a single `Done`.
    pub async fn stream(&self, ep: &Endpoint, req: &Request) -> Result<EventStream> {
        if !req.streams_deltas() {
            let done = self.complete(ep, req).await?;
            return Ok(futures::stream::iter([Ok(Event::Done(done))]).boxed());
        }
        let chunks = self
            .open(self.request(ep, render_for_send(ep, req, true)?))
            .await?;
        Ok(crate::stream::events(chunks, ep.protocol))
    }

    /// Model ids from `GET {base_url}/models`. A failure carries the endpoint's own text.
    pub async fn models(&self, ep: &Endpoint) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Page {
            data: Option<Vec<Model>>,
            error: Option<Value>,
            #[serde(default)]
            has_more: bool,
            last_id: Option<String>,
        }
        #[derive(Deserialize)]
        struct Model {
            id: String,
        }
        let base = ep.route("models")?;
        let cursor = match ep.protocol {
            Protocol::AnthropicMessages => "after_id",
            Protocol::OpenAiChat | Protocol::OpenAiResponses => "after",
        };
        let mut headers = protocol_headers(ep);
        headers.extend(auth_headers(ep));
        let mut url = base.clone();
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        // A broken gateway can advertise an endless sequence of pages.
        for _ in 0..100 {
            let resp = self
                .send(HttpRequest {
                    method: Method::Get,
                    url: url.into(),
                    headers: headers.clone(),
                    body: Vec::new(),
                })
                .await?;
            let page: Page = serde_json::from_slice(&resp.body)
                .map_err(|e| Error::Decode(format!("invalid model list: {e}")))?;
            if let Some(error) = page.error {
                return Err(crate::decode::endpoint_error(&error));
            }
            let data = page
                .data
                .ok_or_else(|| Error::Decode("missing model list".into()))?;
            if data.iter().any(|m| m.id.trim().is_empty()) {
                return Err(Error::Decode("empty model id".into()));
            }
            models.extend(data.into_iter().map(|m| m.id));
            if !page.has_more {
                return Ok(models);
            }
            let next = page
                .last_id
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| Error::Decode("missing model list cursor".into()))?;
            url = base.clone();
            url.query_pairs_mut().append_pair(cursor, &next);
            if !seen.insert(next) {
                return Err(Error::Decode("repeated model list cursor".into()));
            }
        }
        Err(Error::Decode("model list exceeds 100 pages".into()))
    }

    /// Spoken audio (the endpoint's default container) for `text`.
    pub async fn speech(&self, ep: &Endpoint, text: &str, voice: &str) -> Result<Vec<u8>> {
        if ep.protocol == Protocol::AnthropicMessages {
            return Err(Error::Unsupported("speech"));
        }
        let body = to_bytes(json!({"model": ep.model, "input": text, "voice": voice}));
        let resp = self.send(self.json_post(ep, "audio/speech", body)?).await?;
        Ok(resp.body)
    }

    pub async fn embed(&self, ep: &Endpoint, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if ep.protocol == Protocol::AnthropicMessages {
            return Err(Error::Unsupported("embeddings"));
        }
        let body = to_bytes(json!({"model": ep.model, "input": inputs}));
        let resp = self.send(self.json_post(ep, "embeddings", body)?).await?;
        decode_embeddings(&resp.body, inputs.len())
    }

    fn json_post(&self, ep: &Endpoint, path: &str, body: Vec<u8>) -> Result<HttpRequest> {
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        headers.extend(auth_headers(ep));
        Ok(HttpRequest {
            method: Method::Post,
            url: ep.route(path)?.into(),
            headers,
            body,
        })
    }
}

/// Decode into floats directly. Dropping a malformed coordinate would silently
/// change vector dimensions, and a repeated index would pair a vector with the
/// wrong input. Endpoints omitting every index return rows in input order.
fn decode_embeddings(body: &[u8], count: usize) -> Result<Vec<Vec<f32>>> {
    #[derive(Deserialize)]
    struct Reply {
        data: Vec<Row>,
    }
    #[derive(Deserialize)]
    struct Row {
        index: Option<usize>,
        embedding: Vec<f32>,
    }

    let Reply { data } = serde_json::from_slice(body)
        .map_err(|e| Error::Decode(format!("invalid embeddings reply: {e}")))?;
    if data.len() != count {
        return Err(Error::Decode(format!(
            "{} embeddings for {count} inputs",
            data.len()
        )));
    }
    let dimensions = data.first().map_or(0, |r| r.embedding.len());
    let indexed = data.first().is_some_and(|r| r.index.is_some());
    let mut result: Vec<Vec<f32>> = vec![Vec::new(); count];
    for (position, row) in data.into_iter().enumerate() {
        if dimensions == 0
            || row.embedding.len() != dimensions
            || !row.embedding.iter().all(|value| value.is_finite())
        {
            return Err(Error::Decode(format!(
                "invalid embedding at position {position}"
            )));
        }
        let index = row.index.unwrap_or(position);
        if row.index.is_some() != indexed || index >= count || !result[index].is_empty() {
            return Err(Error::Decode(format!(
                "invalid embedding index at position {position}"
            )));
        }
        result[index] = row.embedding;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_bounded_even_if_configured_with_a_large_duration() {
        let retry = Retry {
            attempts: 10,
            base: Duration::MAX,
        };
        assert_eq!(retry.delay(2), Duration::from_secs(60));
        assert_eq!(Retry::default().delay(u32::MAX), Duration::from_secs(60));
    }

    #[test]
    fn embedding_order_can_be_implicit_but_never_ambiguous() {
        let ordered = br#"{"data":[{"embedding":[3.5]},{"embedding":[-1]}]}"#;
        assert_eq!(
            decode_embeddings(ordered, 2).unwrap(),
            [vec![3.5], vec![-1.0]]
        );
        for data in [
            r#"[{"index":1,"embedding":[1]},{"index":1,"embedding":[2]}]"#,
            r#"[{"index":0,"embedding":[1]},{"index":2,"embedding":[2]}]"#,
            r#"[{"index":0,"embedding":[1]},{"embedding":[2]}]"#,
            r#"[{"embedding":[1,"x"]},{"embedding":[2]}]"#,
            r#"[{"embedding":[1e50]},{"embedding":[2]}]"#,
            r#"[{"embedding":[1,2]},{"embedding":[2]}]"#,
            r#"[{"embedding":[]},{"embedding":[]}]"#,
        ] {
            let body = format!(r#"{{"data":{data}}}"#);
            assert!(
                matches!(decode_embeddings(body.as_bytes(), 2), Err(Error::Decode(_))),
                "{data}"
            );
        }
    }
}
