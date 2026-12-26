//! The one interface callers use: `complete`, `stream`, `models`, `speech`, `embed`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::decode::{Decoder, Sse, decode_response};
use crate::error::{Error, Result};
use crate::render::{Rendered, auth_headers, render, render_stream, to_bytes};
use crate::transport::{Chunks, HttpRequest, HttpResponse, Method, StreamResponse, Transport};
use crate::types::{Endpoint, Event, Protocol, Request, Response};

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
            if r.status >= 400 {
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
            if status < 400 {
                return Ok(chunks);
            }
            // Only an error description is needed. A proxy can return an entire
            // HTML page or even keep streaming after the failing status.
            const MAX_ERROR_BYTES: usize = 64 * 1024;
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
        let resp = self.send(self.request(ep, render(ep, req)?)).await?;
        let v: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| Error::Decode(format!("reply is not JSON: {e}")))?;
        decode_response(ep.protocol, &v)
    }

    /// One request, events as they arrive, ending in `Done`. Retries cover only the
    /// connection: once bytes flow, a failure is the caller's to handle. A request that
    /// carries an output schema is sent whole instead, on every wire: some proxies ignore
    /// the schema on a streamed request. The stream then holds a single `Done`.
    pub async fn stream(
        &self,
        ep: &Endpoint,
        req: &Request,
    ) -> Result<BoxStream<'static, Result<Event>>> {
        if req.output_schema.is_some() {
            let done = self.complete(ep, req).await?;
            return Ok(futures::stream::iter([Ok(Event::Done(done))]).boxed());
        }
        let chunks = self.open(self.request(ep, render_stream(ep, req)?)).await?;
        let state = StreamState {
            chunks,
            sse: Sse::default(),
            decoder: Decoder::new(ep.protocol),
            pending: VecDeque::new(),
            ended: false,
        };
        Ok(futures::stream::unfold(state, |mut st| async move {
            loop {
                if let Some(ev) = st.pending.pop_front() {
                    return Some((Ok(ev), st));
                }
                if st.ended {
                    return None;
                }
                let data = match st.chunks.next().await {
                    Some(Ok(c)) => st.sse.push(&c),
                    Some(Err(e)) => {
                        st.ended = true;
                        return Some((Err(e), st));
                    }
                    None => {
                        st.ended = true;
                        let mut data = st.sse.finish();
                        data.push(String::new()); // marks the end of the body
                        data
                    }
                };
                for d in data {
                    let step = if d.is_empty() {
                        st.decoder.finish()
                    } else {
                        serde_json::from_str::<Value>(&d)
                            .map_err(|e| Error::Decode(format!("event is not JSON: {e}")))
                            .and_then(|v| st.decoder.push(&v))
                    };
                    match step {
                        Ok(evs) => st.pending.extend(evs),
                        Err(e) => {
                            st.ended = true;
                            st.pending.clear();
                            return Some((Err(e), st));
                        }
                    }
                }
            }
        })
        .boxed())
    }

    /// Model ids from `GET {base_url}/models`. A failure carries the endpoint's own text.
    pub async fn models(&self, ep: &Endpoint) -> Result<Vec<String>> {
        let mut url = ep.url("models");
        if ep.protocol == Protocol::AnthropicMessages {
            url.push_str("?limit=1000");
        }
        let mut headers = auth_headers(ep);
        if ep.protocol == Protocol::AnthropicMessages {
            headers.push((
                "anthropic-version".into(),
                crate::render::ANTHROPIC_VERSION.into(),
            ));
        }
        let resp = self
            .send(HttpRequest {
                method: Method::Get,
                url,
                headers,
                body: Vec::new(),
            })
            .await?;
        let v: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| Error::Decode(format!("model list is not JSON: {e}")))?;
        Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect())
    }

    /// Spoken audio (the endpoint's default container) for `text`.
    pub async fn speech(&self, ep: &Endpoint, text: &str, voice: &str) -> Result<Vec<u8>> {
        if ep.protocol == Protocol::AnthropicMessages {
            return Err(Error::Unsupported("speech"));
        }
        let body = to_bytes(json!({"model": ep.model, "input": text, "voice": voice}));
        let resp = self.send(self.json_post(ep, "audio/speech", body)).await?;
        Ok(resp.body)
    }

    pub async fn embed(&self, ep: &Endpoint, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if ep.protocol == Protocol::AnthropicMessages {
            return Err(Error::Unsupported("embeddings"));
        }
        let body = to_bytes(json!({"model": ep.model, "input": inputs}));
        let resp = self.send(self.json_post(ep, "embeddings", body)).await?;
        decode_embeddings(&resp.body, inputs.len())
    }

    fn json_post(&self, ep: &Endpoint, path: &str, body: Vec<u8>) -> HttpRequest {
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        headers.extend(auth_headers(ep));
        HttpRequest {
            method: Method::Post,
            url: ep.url(path),
            headers,
            body,
        }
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

struct StreamState {
    chunks: Chunks,
    sse: Sse,
    decoder: Decoder,
    pending: VecDeque<Event>,
    ended: bool,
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
