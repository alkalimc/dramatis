//! Replies -> [`Response`] and [`Event`]s, for all three protocols.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::error::{Error, Result, preview};
use crate::types::{Event, Part, Protocol, Response, Stop, Usage};

fn n(v: &Value, path: &str) -> u64 {
    v.pointer(path).and_then(Value::as_u64).unwrap_or(0)
}

fn s(v: &Value, path: &str) -> String {
    v.pointer(path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn endpoint_error(v: &Value) -> Error {
    let e = v.get("error").unwrap_or(v);
    let text = e
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| e.as_str())
        .map(preview)
        .unwrap_or_else(|| preview(&e.to_string()));
    Error::Endpoint(text)
}

// ---- usage ---------------------------------------------------------------------------

/// Chat: OpenAI-style `prompt_tokens_details.cached_tokens`, or the hit/miss pair some
/// providers report instead. Completion tokens include reasoning.
pub fn chat_usage(u: &Value) -> Usage {
    let (uncached, cached) = match (
        u.get("prompt_cache_hit_tokens"),
        u.get("prompt_cache_miss_tokens"),
    ) {
        (Some(h), Some(m)) if h.is_u64() && m.is_u64() => {
            (m.as_u64().unwrap_or(0), h.as_u64().unwrap_or(0))
        }
        _ => {
            let cached = n(u, "/prompt_tokens_details/cached_tokens");
            (n(u, "/prompt_tokens").saturating_sub(cached), cached)
        }
    };
    Usage {
        uncached_in: uncached,
        cached_in: cached,
        cache_write_in: 0,
        output: n(u, "/completion_tokens"),
        reasoning: n(u, "/completion_tokens_details/reasoning_tokens"),
    }
}

/// Responses: `input_tokens` counts cached ones too; `output_tokens` includes reasoning.
pub fn responses_usage(u: &Value) -> Usage {
    let cached = n(u, "/input_tokens_details/cached_tokens");
    Usage {
        uncached_in: n(u, "/input_tokens").saturating_sub(cached),
        cached_in: cached,
        cache_write_in: 0,
        output: n(u, "/output_tokens"),
        reasoning: n(u, "/output_tokens_details/reasoning_tokens"),
    }
}

/// Messages: `input_tokens` is only the uncached part; `output_tokens` includes thinking.
/// Fields absent in `u` keep their value in `base`, which is how the usage of
/// `message_start` and that of `message_delta` combine.
pub fn messages_usage(base: Usage, u: &Value) -> Usage {
    let pick = |key: &str, old: u64| u.get(key).and_then(Value::as_u64).unwrap_or(old);
    Usage {
        uncached_in: pick("input_tokens", base.uncached_in),
        cached_in: pick("cache_read_input_tokens", base.cached_in),
        cache_write_in: pick("cache_creation_input_tokens", base.cache_write_in),
        output: pick("output_tokens", base.output),
        reasoning: 0,
    }
}

// ---- stop reasons --------------------------------------------------------------------

fn chat_stop(reason: &str) -> Stop {
    match reason {
        "stop" => Stop::EndTurn,
        "tool_calls" | "function_call" => Stop::ToolUse,
        "length" => Stop::MaxTokens,
        "content_filter" => Stop::Refusal,
        other => Stop::Other(other.to_owned()),
    }
}

fn messages_stop(reason: &str) -> Stop {
    match reason {
        "end_turn" | "stop_sequence" => Stop::EndTurn,
        "tool_use" => Stop::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => Stop::MaxTokens,
        "refusal" => Stop::Refusal,
        other => Stop::Other(other.to_owned()),
    }
}

// ---- whole replies -------------------------------------------------------------------

pub(crate) fn decode_body(protocol: Protocol, body: &[u8]) -> Result<Response> {
    let v = serde_json::from_slice(body)
        .map_err(|e| Error::Decode(format!("reply is not JSON: {e}")))?;
    decode_response(protocol, &v)
}

pub fn decode_response(protocol: Protocol, v: &Value) -> Result<Response> {
    match protocol {
        Protocol::OpenAiChat => chat_response(v),
        Protocol::OpenAiResponses => responses_response(v),
        Protocol::AnthropicMessages => messages_response(v),
    }
}

fn chat_response(v: &Value) -> Result<Response> {
    if v.get("error").is_some_and(|e| !e.is_null()) {
        return Err(endpoint_error(v));
    }
    let choice = v
        .pointer("/choices/0")
        .ok_or_else(|| Error::Decode("no choices".into()))?;
    let msg = choice
        .get("message")
        .filter(|msg| msg.is_object())
        .ok_or_else(|| Error::Decode("no chat message".into()))?;
    let mut parts = Vec::new();
    if let Some(t) = msg
        .get("content")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        parts.push(Part::Text(t.to_owned()));
    }
    for c in msg
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        parts.push(Part::ToolCall {
            id: s(c, "/id"),
            name: s(c, "/function/name"),
            args_json: s(c, "/function/arguments"),
        });
    }
    let stop = if msg
        .get("refusal")
        .is_some_and(|r| r.as_str().is_some_and(|r| !r.is_empty()))
    {
        Stop::Refusal
    } else {
        chat_stop(
            choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .unwrap_or("stop"),
        )
    };
    Ok(Response {
        parts,
        stop,
        usage: v.get("usage").map(chat_usage).unwrap_or_default(),
    })
}

/// One finished output item of a responses reply: its parts, and whether it refused.
fn responses_item(item: &Value, parts: &mut Vec<Part>) -> bool {
    let mut refused = false;
    match item["type"].as_str().unwrap_or_default() {
        "reasoning" => parts.push(Part::Native(item.clone())),
        "function_call" => parts.push(Part::ToolCall {
            id: s(item, "/call_id"),
            name: s(item, "/name"),
            args_json: s(item, "/arguments"),
        }),
        "message" => {
            for c in item
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match c["type"].as_str().unwrap_or_default() {
                    "output_text" => parts.push(Part::Text(s(c, "/text"))),
                    "refusal" => refused = true,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    refused
}

fn responses_stop(v: &Value, parts: &[Part], refused: bool) -> Stop {
    if refused {
        return Stop::Refusal;
    }
    if v.get("status").and_then(Value::as_str) == Some("incomplete") {
        return match s(v, "/incomplete_details/reason").as_str() {
            "max_output_tokens" => Stop::MaxTokens,
            "content_filter" => Stop::Refusal,
            other => Stop::Other(other.to_owned()),
        };
    }
    if parts.iter().any(|p| matches!(p, Part::ToolCall { .. })) {
        Stop::ToolUse
    } else {
        Stop::EndTurn
    }
}

fn responses_response(v: &Value) -> Result<Response> {
    if v.get("error").is_some_and(|e| !e.is_null()) || v["status"] == "failed" {
        return Err(endpoint_error(v));
    }
    let mut parts = Vec::new();
    let mut refused = false;
    for item in v
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Decode("no response output".into()))?
    {
        refused |= responses_item(item, &mut parts);
    }
    let stop = responses_stop(v, &parts, refused);
    Ok(Response {
        parts,
        stop,
        usage: v.get("usage").map(responses_usage).unwrap_or_default(),
    })
}

/// A finished content block of a messages reply.
fn messages_block(b: &Value, parts: &mut Vec<Part>) {
    match b["type"].as_str().unwrap_or_default() {
        "text" => parts.push(Part::Text(s(b, "/text"))),
        "tool_use" => parts.push(Part::ToolCall {
            id: s(b, "/id"),
            name: s(b, "/name"),
            args_json: b
                .get("input")
                .map(Value::to_string)
                .unwrap_or_else(|| "{}".into()),
        }),
        "thinking" | "redacted_thinking" => parts.push(Part::Native(b.clone())),
        _ => {}
    }
}

fn messages_response(v: &Value) -> Result<Response> {
    if v["type"] == "error" || v.get("error").is_some_and(|e| !e.is_null()) {
        return Err(endpoint_error(v));
    }
    let stop = messages_stop(
        v.get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn"),
    );
    let mut parts = Vec::new();
    // A refusal carries no usable content: it is read from the stop reason first.
    if stop != Stop::Refusal {
        for b in v
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Decode("no message content".into()))?
        {
            messages_block(b, &mut parts);
        }
    }
    let usage = v
        .get("usage")
        .map(|u| messages_usage(Usage::default(), u))
        .unwrap_or_default();
    Ok(Response { parts, stop, usage })
}

// ---- streams -------------------------------------------------------------------------

pub use crate::stream::Sse;

/// One decoder per streamed reply.
pub struct Decoder(Inner);

enum Inner {
    Chat(ChatStream),
    Responses(ResponsesStream),
    Messages(MessagesStream),
    Done,
}

impl Decoder {
    pub fn new(protocol: Protocol) -> Self {
        Self(match protocol {
            Protocol::OpenAiChat => Inner::Chat(ChatStream::default()),
            Protocol::OpenAiResponses => Inner::Responses(ResponsesStream::default()),
            Protocol::AnthropicMessages => Inner::Messages(MessagesStream::default()),
        })
    }

    pub fn push(&mut self, event: &Value) -> Result<Vec<Event>> {
        let events = match &mut self.0 {
            Inner::Chat(d) => d.push(event),
            Inner::Responses(d) => d.push(event),
            Inner::Messages(d) => d.push(event),
            Inner::Done => return Ok(Vec::new()),
        }?;
        if matches!(events.last(), Some(Event::Done(_))) {
            self.0 = Inner::Done;
        }
        Ok(events)
    }

    // A bare EOF is ambiguous on Chat. Only accept it after a finish reason,
    // otherwise a disconnected response could become a partial tool invocation.
    pub(crate) fn finish_at_eof(&mut self) -> Result<Vec<Event>> {
        if matches!(&self.0, Inner::Chat(d) if d.stop.is_none()) {
            return Err(Error::Decode(
                "chat stream ended without a finish reason or [DONE]".into(),
            ));
        }
        self.finish()
    }

    /// Finish on the Chat sentinel or after another protocol's terminal event.
    pub fn finish(&mut self) -> Result<Vec<Event>> {
        match &mut self.0 {
            Inner::Chat(d) => {
                let events = d.finish();
                self.0 = Inner::Done;
                Ok(events)
            }
            Inner::Done => Ok(Vec::new()),
            _ => Err(Error::Decode("the stream ended without a reply".into())),
        }
    }
}

#[derive(Default)]
struct ChatStream {
    text: String,
    calls: BTreeMap<u64, (String, String, String)>,
    stop: Option<Stop>,
    usage: Usage,
    refused: bool,
    flushed: bool,
}

impl ChatStream {
    fn push(&mut self, v: &Value) -> Result<Vec<Event>> {
        if v.get("error").is_some_and(|e| !e.is_null()) {
            return Err(endpoint_error(v));
        }
        let mut out = Vec::new();
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.usage = chat_usage(u);
        }
        let Some(choice) = v.pointer("/choices/0") else {
            return Ok(out);
        };
        let delta = &choice["delta"];
        for tc in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0);
            let (id, name, args) = self.calls.entry(index).or_default();
            id.push_str(tc["id"].as_str().unwrap_or_default());
            name.push_str(tc["function"]["name"].as_str().unwrap_or_default());
            args.push_str(tc["function"]["arguments"].as_str().unwrap_or_default());
        }
        if let Some(t) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            self.text.push_str(t);
            out.push(Event::TextDelta(t.to_owned()));
        }
        // Some providers stream their reasoning under one of these names.
        for key in ["reasoning_content", "reasoning"] {
            if let Some(t) = delta
                .get(key)
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                out.push(Event::ReasoningDelta(t.to_owned()));
            }
        }
        if delta
            .get("refusal")
            .is_some_and(|r| r.as_str().is_some_and(|r| !r.is_empty()))
        {
            self.refused = true;
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop = Some(chat_stop(reason));
            out.extend(self.flush_calls());
        }
        Ok(out)
    }

    fn flush_calls(&mut self) -> Vec<Event> {
        if std::mem::replace(&mut self.flushed, true) {
            return Vec::new();
        }
        self.calls
            .values()
            .map(|(id, name, args)| Event::ToolCall {
                id: id.clone(),
                name: name.clone(),
                args_json: args.clone(),
            })
            .collect()
    }

    fn finish(&mut self) -> Vec<Event> {
        let mut out = self.flush_calls();
        let mut parts = Vec::new();
        if !self.text.is_empty() {
            parts.push(Part::Text(std::mem::take(&mut self.text)));
        }
        for (id, name, args) in std::mem::take(&mut self.calls).into_values() {
            parts.push(Part::ToolCall {
                id,
                name,
                args_json: args,
            });
        }
        let stop = if self.refused {
            Stop::Refusal
        } else {
            self.stop.take().unwrap_or(Stop::EndTurn)
        };
        out.push(Event::Done(Response {
            parts,
            stop,
            usage: self.usage,
        }));
        out
    }
}

fn tool_event(part: &Part) -> Option<Event> {
    let Part::ToolCall {
        id,
        name,
        args_json,
    } = part
    else {
        return None;
    };
    Some(Event::ToolCall {
        id: id.clone(),
        name: name.clone(),
        args_json: args_json.clone(),
    })
}

/// Some gateways ignore stream=true. Preserve the streaming contract without
/// sending the request again or publishing any text before the JSON is valid.
pub(crate) fn whole_events(reply: Response) -> Vec<Event> {
    let mut events: Vec<_> = reply
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(t) if !t.is_empty() => Some(Event::TextDelta(t.clone())),
            other => tool_event(other),
        })
        .collect();
    events.push(Event::Done(reply));
    events
}

#[derive(Default)]
struct ResponsesStream {
    pending_text: String,
    parts: Vec<Part>,
    refused: bool,
}

impl ResponsesStream {
    fn push(&mut self, v: &Value) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        match v["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => {
                let t = s(v, "/delta");
                if !t.is_empty() {
                    self.pending_text.push_str(&t);
                    out.push(Event::TextDelta(t));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let t = s(v, "/delta");
                if !t.is_empty() {
                    out.push(Event::ReasoningDelta(t));
                }
            }
            "response.output_item.done" => {
                if v["item"]["type"] == "message" {
                    self.pending_text.clear();
                }
                let before = self.parts.len();
                self.refused |= responses_item(&v["item"], &mut self.parts);
                out.extend(self.parts[before..].iter().filter_map(tool_event));
            }
            "response.completed" | "response.incomplete" => {
                let r = v
                    .get("response")
                    .filter(|r| r.is_object())
                    .ok_or_else(|| Error::Decode("missing terminal response".into()))?;
                if r.get("error").is_some_and(|e| !e.is_null()) || r["status"] == "failed" {
                    return Err(endpoint_error(r));
                }
                // A gateway may omit some or all output_item.done events. Use
                // a complete final snapshot without announcing calls twice.
                if let Some(items) = r.get("output").and_then(Value::as_array)
                    && !items.is_empty()
                {
                    let mut parts = Vec::new();
                    for item in items {
                        self.refused |= responses_item(item, &mut parts);
                    }
                    let sent: HashSet<_> = self
                        .parts
                        .iter()
                        .filter_map(|p| match p {
                            Part::ToolCall { id, .. } => Some(id),
                            _ => None,
                        })
                        .collect();
                    out.extend(
                        parts
                            .iter()
                            .filter(|p| matches!(p, Part::ToolCall {id, ..} if !sent.contains(id)))
                            .filter_map(tool_event),
                    );
                    self.parts = parts;
                } else if !self.pending_text.is_empty() && !self.refused {
                    self.parts
                        .push(Part::Text(std::mem::take(&mut self.pending_text)));
                }
                let usage = r.get("usage").map(responses_usage).unwrap_or_default();
                let stop = responses_stop(r, &self.parts, self.refused);
                out.push(Event::Done(Response {
                    parts: std::mem::take(&mut self.parts),
                    stop,
                    usage,
                }));
            }
            "response.failed" => return Err(endpoint_error(v.pointer("/response").unwrap_or(v))),
            "error" => return Err(endpoint_error(v)),
            _ => {}
        }
        Ok(out)
    }
}

#[derive(Default)]
struct MessagesStream {
    /// The block being assembled, and the argument text of a tool call.
    block: Option<Value>,
    index: Option<u64>,
    partial: String,
    parts: Vec<Part>,
    stop: Option<Stop>,
    usage: Usage,
}

/// Append to the original block so replay retains unknown provider fields and
/// signatures without copying an ever-growing prefix for every text delta.
fn append_delta<'a>(block: &mut Value, delta: &'a Value, key: &str) -> Result<&'a str> {
    let invalid = || Error::Decode(format!("invalid {key} delta"));
    let text = delta[key].as_str().ok_or_else(invalid)?;
    let fields = block.as_object_mut().ok_or_else(invalid)?;
    let Value::String(target) = fields
        .entry(key)
        .or_insert_with(|| Value::String(String::new()))
    else {
        return Err(invalid());
    };
    target.push_str(text);
    Ok(text)
}

impl MessagesStream {
    fn check_index(&self, event: &Value) -> Result<()> {
        if self.index != event.get("index").and_then(Value::as_u64) {
            return Err(Error::Decode("unexpected content block index".into()));
        }
        Ok(())
    }

    fn push(&mut self, v: &Value) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        match v["type"].as_str().unwrap_or_default() {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    self.usage = messages_usage(self.usage, u);
                }
            }
            "content_block_start" => {
                if self.block.is_some() || !v["content_block"]["type"].is_string() {
                    return Err(Error::Decode("invalid content block start".into()));
                }
                self.block = Some(v["content_block"].clone());
                self.index = v.get("index").and_then(Value::as_u64);
                self.partial.clear();
            }
            "content_block_delta" => {
                self.check_index(v)?;
                let d = &v["delta"];
                let Some(block) = self.block.as_mut() else {
                    return Err(Error::Decode("delta outside a content block".into()));
                };
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let text = append_delta(block, d, "text")?;
                        out.push(Event::TextDelta(text.to_owned()));
                    }
                    "thinking_delta" => {
                        let text = append_delta(block, d, "thinking")?;
                        out.push(Event::ReasoningDelta(text.to_owned()));
                    }
                    "signature_delta" => {
                        append_delta(block, d, "signature")?;
                    }
                    "input_json_delta" => {
                        let text = d["partial_json"]
                            .as_str()
                            .ok_or_else(|| Error::Decode("invalid tool argument delta".into()))?;
                        self.partial.push_str(text);
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                self.check_index(v)?;
                let Some(mut block) = self.block.take() else {
                    return Err(Error::Decode("stop outside a content block".into()));
                };
                if block["type"] == "tool_use" && !self.partial.is_empty() {
                    block["input"] = serde_json::from_str(&self.partial)
                        .map_err(|e| Error::Decode(format!("tool arguments: {e}")))?;
                }
                let before = self.parts.len();
                messages_block(&block, &mut self.parts);
                out.extend(self.parts[before..].iter().filter_map(tool_event));
            }
            "message_delta" => {
                if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop = Some(messages_stop(r));
                }
                if let Some(u) = v.get("usage") {
                    self.usage = messages_usage(self.usage, u);
                }
            }
            "message_stop" => {
                if self.block.is_some() {
                    return Err(Error::Decode("message ended inside a content block".into()));
                }
                let stop = self.stop.take().unwrap_or(Stop::EndTurn);
                let parts = if stop == Stop::Refusal {
                    Vec::new()
                } else {
                    std::mem::take(&mut self.parts)
                };
                out.push(Event::Done(Response {
                    parts,
                    stop,
                    usage: self.usage,
                }));
            }
            "error" => return Err(endpoint_error(v)),
            _ => {}
        }
        Ok(out)
    }
}
