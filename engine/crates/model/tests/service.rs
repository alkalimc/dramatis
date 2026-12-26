//! The same application calls against each protocol, without a network or keychain.
use std::sync::Arc;

use api::endpoints::{Model, Profile, WireApi};
use futures::TryStreamExt;
use llm::transport::Method;
use llm::{Canned, Llm, MemoryTransport, Retry, Secret};
use model::{
    Client, Error, Event, Message, Part, Request, StaticKeys, Stop, SystemBlock, ToolChoice,
};
use serde_json::{Value, json};

const WIRES: [WireApi; 3] = [WireApi::Chat, WireApi::Responses, WireApi::Messages];

fn profile(wire_api: WireApi, base: &str) -> Profile {
    Profile {
        name: "test".into(),
        wire_api,
        base_url: base.into(),
        models: vec![Model {
            id: "a".into(),
            forced_tool: Some(true),
            cache_breakpoints: Some(2),
            ..Model::default()
        }],
    }
}

fn client(replies: &[&str]) -> (Client, Arc<MemoryTransport>) {
    let transport = Arc::new(MemoryTransport::new(
        replies.iter().map(|body| Ok(Canned::chunked(body, 3))),
    ));
    let keys = StaticKeys(vec![("test".into(), Secret::new("test-key"))]);
    let client = Client::new(Llm::new(transport.clone(), Retry::none()), Arc::new(keys));
    (client, transport)
}

#[tokio::test]
async fn one_client_lists_completes_and_streams_on_every_profile() {
    for (wire, path, whole, events) in [
        (
            WireApi::Chat,
            "chat/completions",
            r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"completion_tokens":1}}"#,
            vec![
                json!({"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}]}),
                json!({"choices":[],"usage":{"completion_tokens":1}}),
            ],
        ),
        (
            WireApi::Responses,
            "responses",
            r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"output_tokens":1}}"#,
            vec![
                json!({"type":"response.output_text.delta","delta":"hi"}),
                json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"output_tokens":1}}}),
            ],
        ),
        (
            WireApi::Messages,
            "messages",
            r#"{"content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"output_tokens":1}}"#,
            vec![
                json!({"type":"message_start","message":{"usage":{"output_tokens":0}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                json!({"type":"message_stop"}),
            ],
        ),
    ] {
        let stream: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        let (client, transport) = client(&[r#"{"data":[{"id":"a"}]}"#, whole, &stream]);
        let profile = profile(wire, "https://example.invalid/");
        let models = client.models(&profile).await.unwrap();
        let target = client.bind(&profile, &models[0]).unwrap();
        let request = Request {
            messages: vec![Message::user("hello")],
            ..Request::default()
        };
        let reply = target.complete(&request).await.unwrap();
        assert_eq!(reply.text(), "hi");
        assert_eq!(reply.stop, Stop::EndTurn);
        assert_eq!(reply.usage.output, 1);
        let events: Vec<_> = target
            .stream(&request)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events, [Event::TextDelta("hi".into()), Event::Done(reply)]);
        let sent = transport.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].method, Method::Get);
        assert_eq!(sent[0].url, "https://example.invalid/v1/models");
        assert!(sent[0].body.is_empty());
        for request in &sent[1..] {
            assert_eq!(request.method, Method::Post);
            assert_eq!(request.url, format!("https://example.invalid/v1/{path}"));
        }
        for request in &sent {
            let header = |key: &str| {
                request
                    .headers
                    .iter()
                    .find(|h| h.0 == key)
                    .map(|h| h.1.as_str())
            };
            if wire == WireApi::Messages {
                assert_eq!(header("x-api-key"), Some("test-key"));
                assert_eq!(header("anthropic-version"), Some("2023-06-01"));
                assert_eq!(header("authorization"), None);
            } else {
                assert_eq!(header("authorization"), Some("Bearer test-key"));
                assert_eq!(header("x-api-key"), None);
                assert_eq!(header("anthropic-version"), None);
            }
        }
    }
}

#[tokio::test]
async fn the_same_history_is_replayable_after_switching_back_and_forth() {
    let (client, transport) = client(&[
        r#"{"choices":[{"message":{"content":"ok"}}]}"#,
        r#"{"output":[]}"#,
        r#"{"content":[]}"#,
    ]);
    let request = Request {
        system: ["A", "B"]
            .map(|text| SystemBlock {
                text: text.into(),
                cache_mark: true,
            })
            .into(),
        messages: vec![
            Message::user("hello"),
            Message::assistant(vec![
                Part::Native(json!({"type":"thinking","signature":"signed"})),
                Part::Text("hi".into()),
            ]),
            Message::assistant(vec![Part::Native(
                json!({"type":"reasoning","encrypted_content":"encrypted"}),
            )]),
            Message::user("continue"),
        ],
        tools: model::tools(&api::tools::shared_tools(&Default::default())),
        tool_choice: ToolChoice::PreferNone,
        ..Request::default()
    };
    for wire in WIRES {
        let target = client
            .bind(&profile(wire, "https://example.invalid/gw/v1/models/"), "a")
            .unwrap();
        target.complete(&request).await.unwrap();
    }
    for (wire, request) in WIRES.into_iter().zip(transport.sent()) {
        let b: Value = serde_json::from_slice(&request.body).unwrap();
        let body = b.to_string();
        assert_eq!(body.contains("signed"), wire == WireApi::Messages);
        assert_eq!(body.contains("encrypted"), wire == WireApi::Responses);
        assert!(request.url.starts_with("https://example.invalid/gw/v1/"));
        assert!(!request.url.contains("/models/"));
        match wire {
            WireApi::Chat => {
                assert_eq!(b["messages"].as_array().unwrap().len(), 5);
                assert_eq!(b["tool_choice"], "none");
            }
            WireApi::Responses => {
                assert_eq!(b["input"].as_array().unwrap().len(), 6);
                assert_eq!(b["tool_choice"], "none");
            }
            WireApi::Messages => {
                assert_eq!(b["messages"].as_array().unwrap().len(), 3);
                assert_eq!(b["tool_choice"]["type"], "auto");
                assert!(b["system"][0].get("cache_control").is_none());
                assert_eq!(b["system"][1]["cache_control"], b["cache_control"]);
                assert_eq!(b["cache_control"]["type"], "ephemeral");
            }
        }
    }
}

#[tokio::test]
async fn model_pages_keep_the_gateway_and_encode_one_opaque_cursor() {
    for (wire, operation, cursor) in [
        (WireApi::Chat, "chat/completions", "after"),
        (WireApi::Responses, "responses", "after"),
        (WireApi::Messages, "messages", "after_id"),
    ] {
        let (client, transport) = client(&[
            r#"{"data":[{"id":"m1"}],"has_more":true,"last_id":"a/b&x=2"}"#,
            r#"{"data":[{"id":"m2"}],"has_more":false}"#,
        ]);
        let profile = profile(
            wire,
            &format!("https://example.invalid/p/v1/{operation}/?tenant=1"),
        );
        assert_eq!(client.models(&profile).await.unwrap(), ["m1", "m2"]);
        let sent = transport.sent();
        assert_eq!(sent[0].url, "https://example.invalid/p/v1/models?tenant=1");
        assert_eq!(
            sent[1].url,
            format!("{}&{cursor}=a%2Fb%26x%3D2", sent[0].url)
        );
        assert_eq!(sent[1].headers, sent[0].headers);
    }
}

#[tokio::test]
async fn broken_pagination_never_returns_a_partial_list_or_loops() {
    let repeat = r#"{"data":[{"id":"a"}],"has_more":true,"last_id":"a"}"#;
    for bad in [
        repeat,
        r#"{"data":[],"has_more":true}"#,
        r#"{"data":[{"id":""}]}"#,
    ] {
        let (client, transport) = client(&[repeat, bad]);
        let profile = profile(WireApi::Chat, "https://example.invalid/v1");
        assert!(matches!(
            client.models(&profile).await,
            Err(Error::Decode(_))
        ));
        assert_eq!(transport.sent().len(), 2);
    }
}

#[tokio::test]
async fn invalid_profiles_never_reach_the_keychain_or_transport() {
    struct Unreadable;
    impl model::Keys for Unreadable {
        fn get(&self, _: &str, _: &str) -> llm::Result<Option<Secret>> {
            panic!("invalid profile reached the credential reader")
        }
    }
    let (client, transport) = client(&[]);
    let client = client.with_keys(Arc::new(Unreadable));
    for (name, url) in [
        ("(proxy)", "https://example.invalid"),
        (" (ProXY) ", "https://example.invalid"),
        ("", "https://example.invalid"),
        ("test", "http://"),
        ("test", "https://user@host"),
    ] {
        let mut p = profile(WireApi::Chat, url);
        p.name = name.into();
        assert!(matches!(client.bind(&p, "typed"), Err(Error::Invalid(_))));
        assert!(matches!(client.models(&p).await, Err(Error::Invalid(_))));
    }
    assert!(transport.sent().is_empty());
}
