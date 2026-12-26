//! No network: fixtures per protocol through the in-memory transport.

use std::sync::Arc;
use std::time::Duration;

use crate::render::{Rendered, auth_headers, render_for_send};
use crate::*;
use futures::StreamExt;
use serde_json::{Value, json};

fn render(ep: &Endpoint, req: &Request) -> Result<Rendered> {
    render_for_send(ep, req, false)
}

fn fixture(name: &str) -> Vec<u8> {
    // Cargo sets the package working directory for each test invocation.
    // A compiled-in path may refer to a different (or removed) checkout.
    std::fs::read(std::path::Path::new("tests/fixtures").join(name)).unwrap()
}

fn endpoint(protocol: Protocol) -> Endpoint {
    Endpoint {
        protocol,
        base_url: "https://example.test/v1/".into(),
        model: "model-a".into(),
        key: Secret::new("sk-secret-value"),
        caps: Caps {
            forced_tool: true,
            ..Caps::default()
        },
    }
}

const ALL: [Protocol; 3] = [
    Protocol::OpenAiChat,
    Protocol::OpenAiResponses,
    Protocol::AnthropicMessages,
];

fn base_request() -> Request {
    Request {
        system: vec![
            SystemBlock {
                text: "rules".into(),
                cache_mark: true,
            },
            SystemBlock {
                text: "persona".into(),
                cache_mark: true,
            },
            SystemBlock {
                text: "scene".into(),
                cache_mark: false,
            },
        ],
        messages: vec![Message::user("hello")],
        tools: vec![ToolSpec {
            name: "search".into(),
            description: "look something up".into(),
            schema: json!({"type": "object", "properties": {"query": {"type": "string"}}}),
        }],
        tool_choice: ToolChoice::Auto,
        effort: Some(Effort::High),
        max_output: Some(4000),
        cache_key: Some("segment-1".into()),
        output_schema: None,
    }
}

fn body(r: &Rendered) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

fn log_key(p: Protocol) -> &'static str {
    if p == Protocol::OpenAiResponses {
        "input"
    } else {
        "messages"
    }
}

fn fixture_reply(p: Protocol) -> Response {
    let name = match p {
        Protocol::OpenAiChat => "chat.json",
        Protocol::OpenAiResponses => "responses.json",
        _ => "messages.json",
    };
    decode::decode_response(p, &serde_json::from_slice(&fixture(name)).unwrap()).unwrap()
}

#[test]
fn render_is_deterministic_with_sorted_keys() {
    for p in ALL {
        let ep = endpoint(p);
        let a = render(&ep, &base_request()).unwrap();
        let b = render(&ep, &base_request()).unwrap();
        assert_eq!(a, b);
        let mut sorted = body(&a);
        sorted.sort_all_objects();
        assert_eq!(serde_json::to_vec(&sorted).unwrap(), a.body, "{p:?}");
    }
}

#[test]
fn headers_and_urls_never_carry_the_secret() {
    for (p, path) in [
        (Protocol::OpenAiChat, "chat/completions"),
        (Protocol::OpenAiResponses, "responses"),
        (Protocol::AnthropicMessages, "messages"),
    ] {
        let ep = endpoint(p);
        let r = render(&ep, &base_request()).unwrap();
        assert_eq!(r.url, format!("https://example.test/v1/{path}"));
        assert!(!format!("{r:?}{ep:?}").contains("sk-secret-value"));
        let auth = auth_headers(&ep);
        assert_eq!(auth.len(), 1);
        let (k, v) = &auth[0];
        if p == Protocol::AnthropicMessages {
            assert_eq!((k.as_str(), v.as_str()), ("x-api-key", "sk-secret-value"));
            assert!(
                r.headers
                    .contains(&("anthropic-version".into(), "2023-06-01".into()))
            );
        } else {
            assert_eq!(v, "Bearer sk-secret-value");
        }
    }
    let mut keyless = endpoint(Protocol::OpenAiChat);
    keyless.key = Secret::default();
    assert!(auth_headers(&keyless).is_empty());
}

/// The cache invariant: one more user message and one assistant reply (with its native
/// blocks) append to the log and change nothing before it.
#[test]
fn appending_a_turn_leaves_the_prefix_byte_identical() {
    for p in ALL {
        let ep = endpoint(p);
        let before = base_request();
        let mut after = before.clone();
        let reply = fixture_reply(p);
        if p != Protocol::OpenAiChat {
            assert!(
                reply.parts.iter().any(|x| matches!(x, Part::Native(_))),
                "{p:?}"
            );
        }
        let calls: Vec<String> = reply.tool_calls().map(|c| c.0.to_owned()).collect();
        after.messages.push(reply.into_message());
        after.messages.push(Message {
            role: Role::Tool,
            parts: calls
                .iter()
                .map(|id| Part::ToolResult {
                    call_id: id.clone(),
                    content: "found".into(),
                    is_error: false,
                })
                .collect(),
        });
        after.messages.push(Message::user("one more"));

        let (a, b) = (
            body(&render(&ep, &before).unwrap()),
            body(&render(&ep, &after).unwrap()),
        );
        let (mut a, mut b) = (a, b);
        let key = log_key(p);
        let (la, lb) = (a[key].take(), b[key].take());
        assert_eq!(a, b, "{p:?}: every field but the log is unchanged");
        let (la, lb) = (la.as_array().unwrap(), lb.as_array().unwrap());
        assert!(lb.len() > la.len());
        for (x, y) in la.iter().zip(lb) {
            assert_eq!(x.to_string(), y.to_string(), "{p:?}");
        }
    }
}

#[test]
fn messages_cache_policy_and_effort() {
    let ep = endpoint(Protocol::AnthropicMessages);
    let mut req = base_request();
    req.output_schema = Some(json!({"type": "object"}));
    let b = body(&render(&ep, &req).unwrap());
    assert_eq!(b["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(b["thinking"], json!({"type": "adaptive"}));
    assert_eq!(b["output_config"]["effort"], "high");
    assert_eq!(
        b["output_config"]["format"],
        json!({"type": "json_schema", "schema": {"type": "object"}})
    );
    assert_eq!(b["max_tokens"], 4000);
    let sys = b["system"].as_array().unwrap();
    assert!(sys[0].get("cache_control").is_some() && sys[1].get("cache_control").is_some());
    assert!(sys[2].get("cache_control").is_none());
    assert_eq!(b["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(b["tool_choice"], json!({"type": "auto"}));
    assert!(b.get("prompt_cache_key").is_none() && b.get("store").is_none());

    let mut tight = endpoint(Protocol::AnthropicMessages);
    tight.caps.cache_breakpoints = Some(2);
    let b = body(&render(&tight, &req).unwrap());
    assert!(b.get("cache_control").is_some());
    assert!(b["system"][0].get("cache_control").is_none());
    assert!(b["system"][1].get("cache_control").is_some());
    tight.caps.cache_breakpoints = Some(0);
    let b = body(&render(&tight, &req).unwrap());
    assert!(b.get("cache_control").is_none());
    assert!(b["system"][0].get("cache_control").is_none());
}

#[test]
fn openai_cache_effort_and_structured_output() {
    let mut req = base_request();
    req.output_schema = Some(json!({"type": "object"}));
    let b = body(&render(&endpoint(Protocol::OpenAiResponses), &req).unwrap());
    assert_eq!(b["prompt_cache_key"], "segment-1");
    assert_eq!(b["store"], false);
    assert_eq!(b["reasoning"]["effort"], "high");
    assert_eq!(b["text"]["format"]["type"], "json_schema");
    assert_eq!(b["max_output_tokens"], 4000);
    assert!(b.get("thinking").is_none() && b.get("cache_control").is_none());
    assert_eq!(b["input"][0], json!({"role": "system", "content": "rules"}));

    req.effort = Some(Effort::Max);
    let b = body(&render(&endpoint(Protocol::OpenAiChat), &req).unwrap());
    assert!(b.get("prompt_cache_key").is_none() && b.get("store").is_none());
    assert_eq!(b["reasoning_effort"], "high");
    assert_eq!(b["response_format"]["type"], "json_schema");
    assert_eq!(b["max_completion_tokens"], 4000);
    let b = body(&render_for_send(&endpoint(Protocol::OpenAiChat), &req, true).unwrap());
    assert_eq!(b["stream"], true);
    assert_eq!(b["stream_options"]["include_usage"], true);
}

#[test]
fn forced_tool_errors_and_foreign_history_filtering_match_live_calls() {
    let mut req = base_request();
    req.tool_choice = ToolChoice::Tool("search".into());
    let b = body(&render(&endpoint(Protocol::OpenAiResponses), &req).unwrap());
    assert_eq!(
        b["tool_choice"],
        json!({"type": "function", "name": "search"})
    );
    // The messages protocol never gets one, whatever the caps claim.
    assert!(matches!(
        render(&endpoint(Protocol::AnthropicMessages), &req),
        Err(Error::ForcedToolNotAllowed)
    ));
    let mut no_force = endpoint(Protocol::OpenAiChat);
    no_force.caps.forced_tool = false;
    assert!(matches!(
        render(&no_force, &req),
        Err(Error::ForcedToolNotAllowed)
    ));

    let thinking = Part::Native(
        json!({"type": "thinking", "thinking": "x", "signature": "private-signature"}),
    );
    let mut req = base_request();
    req.messages.push(Message::assistant(vec![
        thinking,
        Part::Text("portable-answer".into()),
    ]));
    for p in ALL {
        let rendered = body(&render(&endpoint(p), &req).unwrap()).to_string();
        assert!(rendered.contains("portable-answer"), "{p:?}");
        assert_eq!(
            rendered.contains("private-signature"),
            p == Protocol::AnthropicMessages,
            "{p:?}"
        );
    }
}

#[test]
fn whole_replies_normalise_parts_stop_and_usage() {
    let m = fixture_reply(Protocol::AnthropicMessages);
    assert_eq!(m.stop, Stop::ToolUse);
    assert_eq!(
        m.usage,
        Usage {
            uncached_in: 12,
            cached_in: 5000,
            cache_write_in: 300,
            output: 80,
            reasoning: 0
        }
    );
    assert!(matches!(&m.parts[0], Part::Native(v) if v["signature"] == "sig-abc=="));
    assert_eq!(m.text(), "Checking.");
    assert_eq!(
        m.tool_calls().next().unwrap(),
        ("toolu_1", "search", "{\"query\":\"harbour\"}")
    );

    let r = fixture_reply(Protocol::OpenAiResponses);
    assert_eq!(r.stop, Stop::ToolUse);
    assert_eq!(
        r.usage,
        Usage {
            uncached_in: 200,
            cached_in: 800,
            cache_write_in: 0,
            output: 90,
            reasoning: 40
        }
    );
    assert!(matches!(&r.parts[0], Part::Native(v) if v["type"] == "reasoning"));

    let c = fixture_reply(Protocol::OpenAiChat);
    assert_eq!(c.stop, Stop::ToolUse);
    assert_eq!(c.usage, r.usage);
    let hm: Value = serde_json::from_slice(&fixture("chat_hitmiss.json")).unwrap();
    let u = decode::decode_response(Protocol::OpenAiChat, &hm).unwrap();
    assert_eq!(
        (u.usage.uncached_in, u.usage.cached_in, u.stop),
        (300, 700, Stop::EndTurn)
    );

    let refused: Value = serde_json::from_slice(&fixture("messages_refusal.json")).unwrap();
    let r = decode::decode_response(Protocol::AnthropicMessages, &refused).unwrap();
    assert_eq!(r.stop, Stop::Refusal);
    assert!(r.parts.is_empty(), "content of a refusal is not read");
}

async fn collect(p: Protocol, name: &str, chunk: usize) -> Vec<Event> {
    let t = Arc::new(MemoryTransport::new([Ok(Canned::chunked(
        fixture(name),
        chunk,
    ))]));
    let llm = Llm::new(t, Retry::none());
    let s = llm.stream(&endpoint(p), &base_request()).await.unwrap();
    s.map(|e| e.unwrap()).collect().await
}

#[tokio::test]
async fn a_structured_output_request_is_sent_whole_on_every_wire() {
    for (p, name) in [
        (Protocol::OpenAiChat, "chat.json"),
        (Protocol::OpenAiResponses, "responses.json"),
        (Protocol::AnthropicMessages, "messages.json"),
    ] {
        let t = Arc::new(MemoryTransport::new([Ok(Canned::chunked(
            fixture(name),
            1 << 16,
        ))]));
        let llm = Llm::new(t.clone(), Retry::none());
        let mut req = base_request();
        req.output_schema = Some(json!({"type": "object"}));
        let events: Vec<Event> = llm
            .stream(&endpoint(p), &req)
            .await
            .unwrap()
            .map(|e| e.unwrap())
            .collect()
            .await;
        assert_eq!(events, [Event::Done(fixture_reply(p))], "{p:?}");
        let sent: Value = serde_json::from_slice(&t.sent()[0].body).unwrap();
        assert!(sent.get("stream").is_none(), "{p:?}");
    }
}

#[tokio::test]
async fn streams_decode_to_the_same_response_as_whole_replies() {
    for (p, name, whole) in [
        (
            Protocol::AnthropicMessages,
            "messages.sse",
            fixture_reply(Protocol::AnthropicMessages),
        ),
        (
            Protocol::OpenAiResponses,
            "responses.sse",
            fixture_reply(Protocol::OpenAiResponses),
        ),
        (
            Protocol::OpenAiChat,
            "chat.sse",
            fixture_reply(Protocol::OpenAiChat),
        ),
    ] {
        // Odd chunk sizes split events and multi-byte boundaries.
        for chunk in [7, 64, 1 << 16] {
            let events = collect(p, name, chunk).await;
            let Some(Event::Done(done)) = events.last() else {
                panic!("{p:?}: no Done")
            };
            assert_eq!(done, &whole, "{p:?} chunk {chunk}");
            let text: String = events
                .iter()
                .filter_map(|e| {
                    if let Event::TextDelta(t) = e {
                        Some(t.as_str())
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(text, "Checking.");
            let calls: Vec<_> = events
                .iter()
                .filter(|e| matches!(e, Event::ToolCall { .. }))
                .collect();
            assert_eq!(calls.len(), 1, "{p:?}");
            if p != Protocol::OpenAiChat {
                assert!(
                    events.iter().any(|e| matches!(e, Event::ReasoningDelta(_))),
                    "{p:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_stream_that_stops_early_is_an_error() {
    let cut = String::from_utf8(fixture("messages.sse")).unwrap();
    let cut = &cut[..cut.find("event: message_delta").unwrap()];
    let t = Arc::new(MemoryTransport::new([Ok(Canned::ok(cut))]));
    let llm = Llm::new(t, Retry::none());
    let s = llm
        .stream(&endpoint(Protocol::AnthropicMessages), &base_request())
        .await
        .unwrap();
    let all: Vec<_> = s.collect().await;
    assert!(matches!(all.last(), Some(Err(Error::Decode(_)))));
}

#[tokio::test]
async fn complete_sends_the_rendered_request_with_auth() {
    let t = Arc::new(MemoryTransport::new([Ok(Canned::ok(fixture(
        "messages.json",
    )))]));
    let llm = Llm::new(t.clone(), Retry::none());
    let ep = endpoint(Protocol::AnthropicMessages);
    let r = llm.complete(&ep, &base_request()).await.unwrap();
    assert_eq!(r.stop, Stop::ToolUse);
    let sent = t.sent();
    assert_eq!(sent[0].body, render(&ep, &base_request()).unwrap().body);
    assert!(
        sent[0]
            .headers
            .contains(&("x-api-key".into(), "sk-secret-value".into()))
    );
    assert!(!format!("{:?}", sent[0]).contains("sk-secret-value"));
}

#[tokio::test]
async fn errors_map_and_only_transient_ones_retry() {
    let ep = endpoint(Protocol::OpenAiResponses);
    let retry = Retry {
        attempts: 3,
        base: Duration::from_millis(1),
    };
    let overloaded = Canned::status(
        529,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
    );
    let limited = Canned::status(429, r#"{"error":{"message":"slow down"}}"#);
    let t = Arc::new(MemoryTransport::new([
        Ok(limited.clone()),
        Err(Error::Transport("reset".into())),
        Ok(Canned::ok(fixture("responses.json"))),
    ]));
    let r = Llm::new(t.clone(), retry)
        .complete(&ep, &base_request())
        .await
        .unwrap();
    assert_eq!(r.stop, Stop::ToolUse);
    assert_eq!(t.sent().len(), 3);

    let t = Arc::new(MemoryTransport::new([
        Ok(limited.clone()),
        Ok(limited),
        Ok(overloaded),
    ]));
    let e = Llm::new(t.clone(), retry)
        .complete(&ep, &base_request())
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "HTTP 529: busy");
    assert_eq!(t.sent().len(), 3, "bounded");

    let bad = Canned::status(400, r#"{"error":{"message":"bad schema"}}"#);
    let t = Arc::new(MemoryTransport::new([Ok(bad)]));
    let e = Llm::new(t.clone(), retry)
        .complete(&ep, &base_request())
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "HTTP 400: bad schema");
    assert_eq!(t.sent().len(), 1, "a client error is final");

    let t = Arc::new(MemoryTransport::new([Ok(Canned::status(401, "nope"))]));
    let e = Llm::new(t, retry)
        .stream(&ep, &base_request())
        .await
        .err()
        .unwrap();
    assert!(matches!(e, Error::Http { status: 401, .. }));
}

#[tokio::test]
async fn a_long_rate_limit_is_final_and_typed() {
    let ep = endpoint(Protocol::OpenAiResponses);
    let retry = Retry {
        attempts: 3,
        base: Duration::from_millis(1),
    };
    let body = r#"{"error":{"message":"all slots full"}}"#;
    let t = Arc::new(MemoryTransport::new([Ok(
        Canned::status(429, body).retry_after(3600)
    )]));
    let e = Llm::new(t.clone(), retry)
        .stream(&ep, &base_request())
        .await
        .err()
        .unwrap();
    assert!(matches!(
        &e,
        Error::RateLimited {
            retry_after: Some(3600),
            ..
        }
    ));
    assert_eq!(
        e.to_string(),
        "HTTP 429 (retry after 3600 s): all slots full"
    );
    assert_eq!(t.sent().len(), 1, "no waiting out an hour inside a call");

    // Without a hint the limit is retried a few times, then reported as such.
    let t = Arc::new(MemoryTransport::new([
        Ok(Canned::status(429, body)),
        Ok(Canned::status(429, body)),
        Ok(Canned::status(429, body)),
    ]));
    let e = Llm::new(t.clone(), retry)
        .complete(&ep, &base_request())
        .await
        .unwrap_err();
    assert!(matches!(
        e,
        Error::RateLimited {
            retry_after: None,
            ..
        }
    ));
    assert_eq!(t.sent().len(), 3);
}

#[tokio::test]
async fn models_speech_and_embeddings() {
    let ep = endpoint(Protocol::AnthropicMessages);
    let list = r#"{"data":[{"id":"claude-a"},{"id":"claude-b"}]}"#;
    let t = Arc::new(MemoryTransport::new([
        Ok(Canned::ok(list)),
        Ok(Canned::status(
            401,
            r#"{"error":{"message":"invalid key"}}"#,
        )),
    ]));
    let llm = Llm::new(t.clone(), Retry::none());
    assert_eq!(llm.models(&ep).await.unwrap(), ["claude-a", "claude-b"]);
    assert_eq!(
        llm.models(&ep).await.unwrap_err().to_string(),
        "HTTP 401: invalid key"
    );
    assert!(
        t.sent()[0]
            .url
            .starts_with("https://example.test/v1/models")
    );
    assert!(matches!(
        llm.speech(&ep, "hi", "v").await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        llm.embed(&ep, &["a".into()]).await,
        Err(Error::Unsupported(_))
    ));

    let oa = endpoint(Protocol::OpenAiChat);
    let emb = r#"{"data":[{"index":1,"embedding":[0.5,1.5]},{"index":0,"embedding":[1.0,2.0]}]}"#;
    let t = Arc::new(MemoryTransport::new([
        Ok(Canned::ok([1u8, 2, 3])),
        Ok(Canned::ok(emb)),
    ]));
    let llm = Llm::new(t.clone(), Retry::none());
    assert_eq!(llm.speech(&oa, "hello", "alloy").await.unwrap(), [1, 2, 3]);
    let v = llm.embed(&oa, &["a".into(), "b".into()]).await.unwrap();
    assert_eq!(v, [vec![1.0, 2.0], vec![0.5, 1.5]]);
    let sent = t.sent();
    assert!(sent[0].url.ends_with("/audio/speech") && sent[1].url.ends_with("/embeddings"));
    let b: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(
        (b["input"].as_str(), b["voice"].as_str()),
        (Some("hello"), Some("alloy"))
    );
}

#[test]
fn sse_handles_every_line_ending_across_utf8_and_chunk_boundaries() {
    let bytes =
        "\u{feff}data: 青\r\ndata: 色\r\r: comment\n\ndata: ok\n\r\ndata: [DONE]\n\ndata: tail"
            .as_bytes();
    for size in 1..=bytes.len() {
        let mut parser = stream::Sse::default();
        let mut output = Vec::new();
        for mut chunk in bytes.chunks(size) {
            while let Some(payload) = parser.next_payload(&mut chunk) {
                output.push(String::from_utf8(payload).unwrap());
            }
        }
        output.extend(parser.last_payload().map(|v| String::from_utf8(v).unwrap()));
        assert_eq!(output, ["青\n色", "ok", "[DONE]", "tail"]);
    }
}

async fn read_stream(protocol: Protocol, body: &[u8], size: usize) -> Vec<Result<Event>> {
    let transport = Arc::new(MemoryTransport::new([Ok(Canned::chunked(body, size))]));
    Llm::new(transport, Retry::none())
        .stream(&endpoint(protocol), &base_request())
        .await
        .unwrap()
        .collect()
        .await
}

#[tokio::test]
async fn heartbeats_do_not_finish_a_reply_and_terminal_events_ignore_trailing_bytes() {
    for (protocol, file) in [
        (Protocol::OpenAiChat, "chat.sse"),
        (Protocol::OpenAiResponses, "responses.sse"),
        (Protocol::AnthropicMessages, "messages.sse"),
    ] {
        let mut body = b"data:\r\n\r\ndata:   \n\n".to_vec();
        body.extend(fixture(file));
        body.extend(b"\n\ndata: invalid\n\n");
        for size in [1, body.len()] {
            let events = read_stream(protocol, &body, size).await;
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, Ok(Event::Done(_))))
                    .count(),
                1
            );
            assert!(
                matches!(events.last(), Some(Ok(Event::Done(reply))) if reply.text() == "Checking."),
                "{events:?}"
            );
        }
    }
}

#[tokio::test]
async fn truncated_chat_and_malformed_events_preserve_prior_text_then_fail_once() {
    let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n";
    for suffix in [
        b"".as_slice(),
        b"data: not json\n\n",
        b"data: {\"ignored\":\"\xff\"}\n\n",
    ] {
        let body = [first.as_slice(), suffix].concat();
        for size in [1, body.len()] {
            let events = read_stream(Protocol::OpenAiChat, &body, size).await;
            assert!(
                matches!(events.as_slice(),
                [Ok(Event::TextDelta(text)), Err(Error::Decode(_))] if text == "ok"),
                "{events:?}"
            );
        }
    }
    // Compatible proxies may omit either completion signal, but not both.
    for suffix in [
        b"data: [DONE]".as_slice(),
        b"data: {\"choices\":[{\"finish_reason\":\"stop\"}]}",
    ] {
        let body = [first.as_slice(), suffix].concat();
        let events = read_stream(Protocol::OpenAiChat, &body, 1).await;
        assert!(matches!(events.last(), Some(Ok(Event::Done(reply))) if reply.text() == "ok"));
    }
}

#[test]
fn malformed_message_blocks_return_errors_instead_of_panicking_or_losing_content() {
    for malformed in [
        json!({"type":"content_block_start","content_block":false}),
        json!({"type":"content_block_stop"}),
        json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}}),
    ] {
        let mut decoder = decode::Decoder::new(Protocol::AnthropicMessages);
        assert!(matches!(decoder.push(&malformed), Err(Error::Decode(_))));
    }
    let mut decoder = decode::Decoder::new(Protocol::AnthropicMessages);
    decoder
        .push(&json!({"type":"content_block_start","content_block":{"type":"text","text":[]}}))
        .unwrap();
    assert!(matches!(
        decoder.push(&json!({"type":"content_block_stop","index":7})),
        Err(Error::Decode(_))
    ));
    let delta = json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}});
    assert!(matches!(decoder.push(&delta), Err(Error::Decode(_))));
    assert!(matches!(
        decoder.push(&json!({"type":"message_stop"})),
        Err(Error::Decode(_))
    ));
}

#[test]
fn message_deltas_accumulate_text_and_fragmented_native_signatures() {
    let mut decoder = decode::Decoder::new(Protocol::AnthropicMessages);
    decoder.push(&json!({"type":"content_block_start","content_block":{"type":"thinking","thinking":""}})).unwrap();
    let delta =
        json!({"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"x"}});
    for _ in 0..10_000 {
        decoder.push(&delta).unwrap();
    }
    for signature in ["abc", "xyz"] {
        decoder.push(&json!({"type":"content_block_delta","delta":{"type":"signature_delta","signature":signature}})).unwrap();
    }
    decoder.push(&json!({"type":"content_block_stop"})).unwrap();
    let result = decoder.push(&json!({"type":"message_stop"})).unwrap();
    let [Event::Done(reply)] = result.as_slice() else {
        panic!()
    };
    let [Part::Native(block)] = reply.parts.as_slice() else {
        panic!()
    };
    assert_eq!(block["thinking"], "x".repeat(10_000));
    assert_eq!(block["signature"], "abcxyz");
}

#[test]
fn interleaved_chat_calls_follow_wire_indices_without_allocating_sparse_slots() {
    let mut decoder = decode::Decoder::new(Protocol::OpenAiChat);
    let first = json!({"index":0, "id":"a","function":{"name":"one","arguments":"{}"}});
    let second = json!({"index":u64::MAX, "id":"b","function":{"name":"two","arguments":"{"}});
    let tail = json!({"index":u64::MAX, "function":{"arguments":"}"}});
    for tc in [second, first, tail] {
        decoder
            .push(&json!({"choices":[{"delta":{"tool_calls":[tc]}}]}))
            .unwrap();
    }
    let events = decoder.finish().unwrap();
    assert!(matches!(events.as_slice(), [
        Event::ToolCall {id:a,..}, Event::ToolCall{id:b,args_json,..},Event::Done(_)
    ] if a == "a" && b == "b" && args_json == "{}"));
}

#[tokio::test]
async fn redirects_and_broken_model_lists_are_not_successful_empty_results() {
    let t = Arc::new(MemoryTransport::new([
        Ok(Canned::status(307, "")),
        Ok(Canned::status(308, "")),
        Ok(Canned::ok(r#"{"error":{"message":"invalid"}}"#)),
        Ok(Canned::ok(r#"{"data":[{"id":"a"},{}]}"#)),
    ]));
    let ep = endpoint(Protocol::OpenAiChat);
    let llm = Llm::new(t.clone(), Retry::default());
    assert!(matches!(
        llm.models(&ep).await,
        Err(Error::Http { status: 307, .. })
    ));
    assert!(matches!(
        llm.stream(&ep, &base_request()).await,
        Err(Error::Http { status: 308, .. })
    ));
    assert!(matches!(llm.models(&ep).await, Err(Error::Endpoint(msg)) if msg == "invalid"));
    assert!(matches!(llm.models(&ep).await, Err(Error::Decode(_))));
    assert_eq!(t.sent().len(), 4);
}

#[test]
fn bounded_endpoint_diagnostics_and_private_request_debug_output() {
    let message = "青".repeat(1_000);
    let body = json!({"error":{"message":message}}).to_string();
    let Error::Http { message, .. } = Error::from_status(400, body.as_bytes(), None) else {
        panic!()
    };
    assert_eq!(message.chars().count(), 500);

    let mut ep = endpoint(Protocol::OpenAiChat);
    ep.base_url = "https://user:private@example.test/v1".into();
    let rendered = render(&ep, &base_request()).unwrap();
    assert!(!format!("{rendered:?}").contains("private"));
    let request = transport::HttpRequest {
        method: transport::Method::Post,
        url: rendered.url,
        headers: auth_headers(&ep),
        body: rendered.body,
    };
    let log = format!("{request:?}");
    assert!(!log.contains("private") && !log.contains(ep.key.expose()));
}

#[test]
fn malformed_whole_replies_fail_and_terminal_snapshots_recover_missing_items() {
    for protocol in ALL {
        assert!(matches!(
            decode::decode_response(protocol, &json!({"choices":[{}]})),
            Err(Error::Decode(_))
        ));
    }
    let body = json!({"status":"completed","output":[
        {"type":"message","content":[{"type":"output_text","text":"hello"}]},
        {"type":"function_call","call_id":"1","name":"search","arguments":"{}"}
    ]});
    let mut decoder = decode::Decoder::new(Protocol::OpenAiResponses);
    let events = decoder
        .push(&json!({"type":"response.completed","response":body}))
        .unwrap();
    assert!(matches!(events.as_slice(),
        [Event::ToolCall{name,..},Event::Done(reply)] if name == "search" && reply.text() == "hello"));
}

#[test]
fn direct_decoders_never_replay_a_terminal_event() {
    for protocol in ALL {
        let mut decoder = decode::Decoder::new(protocol);
        let marker = match protocol {
            Protocol::OpenAiChat => None,
            Protocol::OpenAiResponses => Some(json!({"type":"response.completed","response":{}})),
            Protocol::AnthropicMessages => Some(json!({"type":"message_stop"})),
        };
        if let Some(event) = marker {
            assert!(matches!(
                decoder.push(&event).unwrap().as_slice(),
                [Event::Done(_)]
            ));
            assert!(decoder.push(&event).unwrap().is_empty());
        } else {
            assert!(matches!(
                decoder.finish().unwrap().as_slice(),
                [Event::Done(_)]
            ));
        }
        assert!(decoder.finish().unwrap().is_empty());
    }
}

#[tokio::test]
async fn gateways_returning_whole_json_for_a_stream_still_emit_one_reply() {
    for (wire, file) in [
        (Protocol::OpenAiChat, "chat.json"),
        (Protocol::OpenAiResponses, "responses.json"),
        (Protocol::AnthropicMessages, "messages.json"),
    ] {
        let mut body = b" \r\n".to_vec();
        body.extend(fixture(file));
        for size in [1, body.len()] {
            let events = read_stream(wire, &body, size).await;
            assert!(matches!(events.as_slice(), [
                Ok(Event::TextDelta(text)), Ok(Event::ToolCall { name, .. }), Ok(Event::Done(reply))
            ] if text == "Checking." && name == "search" && *reply == fixture_reply(wire)));
        }
        let error = read_stream(wire, br#"{"error":{"message":"busy"}}"#, 2).await;
        assert!(matches!(error.as_slice(), [Err(Error::Endpoint(msg))] if msg == "busy"));
        let broken = read_stream(wire, br#"{"partial":"#, 2).await;
        assert!(matches!(broken.as_slice(), [Err(Error::Decode(_))]));
    }
}

#[test]
fn responses_snapshots_fill_gaps_without_repeating_tool_events() {
    let mut decoder = decode::Decoder::new(Protocol::OpenAiResponses);
    let call = json!({"type":"function_call","call_id":"c","name":"search","arguments":"{}"});
    let first = decoder
        .push(&json!({"type":"response.output_item.done","item":call}))
        .unwrap();
    assert!(matches!(first.as_slice(), [Event::ToolCall { .. }]));
    let final_events = decoder
        .push(&json!({"type":"response.completed","response":{"output":[
            call, {"type":"message","content":[{"type":"output_text","text":"ok"}]}
        ]}}))
        .unwrap();
    assert!(
        matches!(final_events.as_slice(), [Event::Done(r)] if r.text() == "ok" && r.tool_calls().count() == 1)
    );

    let mut decoder = decode::Decoder::new(Protocol::OpenAiResponses);
    decoder
        .push(&json!({"type":"response.output_text.delta","delta":"ok"}))
        .unwrap();
    let events = decoder
        .push(&json!({"type":"response.completed","response":{"usage":{"output_tokens":2}}}))
        .unwrap();
    assert!(
        matches!(events.as_slice(), [Event::Done(r)] if r.text() == "ok" && r.usage.output == 2)
    );
}
