//! The tool API stays the same when a conversation changes transports.
mod common;

use api::endpoints::{Endpoints, WireApi};
use api::views::ToolAction;
use common::*;
use serde_json::{Value, json};
use world::channel;

fn transport(wire: WireApi, native: bool) -> Endpoints {
    let mut ep = endpoints(wire, true, None);
    ep.profiles[0].models[0].native_tools = Some(native);
    ep
}

fn envelope(name: &str, args: Value) -> Reply {
    say(&format!(
        "action\n{}",
        json!({"name":name,"arguments":args})
    ))
}

fn no_native(value: &Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                assert!(
                    !matches!(
                        k.as_str(),
                        "tools"
                            | "tool_choice"
                            | "tool_calls"
                            | "tool_call_id"
                            | "response_format"
                            | "call_id"
                    ),
                    "{k}"
                );
                if k == "role" {
                    assert_ne!(v, "tool");
                }
                if k == "type" {
                    assert!(!matches!(
                        v.as_str(),
                        Some("tool_use" | "tool_result" | "function_call" | "function_call_output")
                    ));
                }
                no_native(v);
            }
        }
        Value::Array(a) => a.iter().for_each(no_native),
        _ => {}
    }
}

#[tokio::test]
async fn search_is_the_same_action_and_the_next_model_can_replay_both_transports() {
    for wire in WIRES {
        let e = env_with(transport(wire, true), |_| {});
        let d = e.agent.open_direct(&p("ann")).unwrap();
        let args = json!({"query":"forge blade"});
        e.fake.push([
            call("search", args.clone()),
            say("First answer."),
            envelope("search", args),
            say("Second answer."),
            say("Third answer."),
        ]);
        e.agent.send(d, "hello", None).await.unwrap();
        e.agent.set_endpoints(transport(wire, false)).unwrap();
        e.agent.send(d, "hello again", None).await.unwrap();
        e.agent.set_endpoints(transport(wire, true)).unwrap();
        e.agent.send(d, "thanks", None).await.unwrap();
        let sent = e.fake.json();
        assert_eq!(sent.len(), 5);
        assert!(sent[0]["tools"].is_array());
        for request in &sent[2..4] {
            no_native(request);
            let body = request.to_string();
            assert!(body.contains("tool_result") && body.contains("forge blade"));
        }
        assert!(sent[4]["tools"].is_array());
        assert!(sent[4].to_string().contains("text_call_"));
        assert_eq!(segments(&e.agent, d).len(), 1);
        let h = e.agent.history(d, None, 10).unwrap();
        for msg in [&h[1], &h[3]] {
            assert!(
                matches!(&msg.actions[..], [ToolAction::Search{query}] if query=="forge blade")
            );
        }
        assert_eq!(h[3].text, "Second answer.");
        for ev in e.sink.take() {
            if let agent::Event::MessageDelta(d) = ev {
                assert!(!d.delta.contains("tool_call") && !d.delta.contains("arguments"));
            }
        }
    }
}

#[tokio::test]
async fn invalid_envelopes_do_not_execute_or_stream_any_part_of_the_action() {
    let e = env_with(transport(WireApi::Chat, false), |_| {});
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let plain = r#"{"name":"remember","arguments":{"text":"PRIVATE_MARK"}}"#;
    for invalid in [
        format!("tool_call\n{plain}\ntool_call\n{plain}"),
        format!("tool_call\n{plain}\nmore"),
        format!("tool_call\n{plain}\n```\n```"),
        format!("{}\ntool_call\n{plain}", "hello ".repeat(50)),
        String::from("tool_call\n{broken"),
        String::from("tool_call\n{\"name\":\"remember\",\"arguments\":[]}"),
        String::from("tool_call\n{\"name\":\"unknown\",\"arguments\":{}}"),
    ] {
        e.fake.push([say(&invalid), say("Nothing changed.")]);
        e.agent.send(host, "hello", None).await.unwrap();
        assert!(!log_bytes(&e.agent, host).contains("PRIVATE_MARK"));
        let events = e.sink.take();
        for event in events {
            if let agent::Event::MessageDelta(m) = event {
                assert!("Nothing changed.".contains(&m.delta), "{m:?}");
            }
        }
    }
    assert!(
        e.agent
            .with_world(|w| world::fact::all(w, false).unwrap().is_empty())
    );
    assert_eq!(e.fake.left(), 0);
}

#[tokio::test]
async fn both_transports_check_arguments_and_respect_the_stop_step() {
    for native in [true, false] {
        let e = env_with(transport(WireApi::Chat, native), |c| {
            c.agent.turn_loop.max_steps = 2
        });
        let d = e.agent.open_direct(&p("ann")).unwrap();
        let ask = if native { call } else { envelope };
        e.fake.push([
            ask("search", json!({"query":"tea","as_person":"bo"})),
            ask("request_join", json!({"person":"bo"})),
            say("I will ask first."),
        ]);
        e.agent.send(d, "hello", None).await.unwrap();
        assert_eq!(e.fake.bodies().len(), 3);
        assert!(e.fake.json()[1].to_string().contains("as_person"));
        let history = e.agent.history(d, None, 8).unwrap();
        assert_eq!(history.len(), 2);
        assert!(history[1].actions.is_empty());
        assert_eq!(history[1].text, "I will ask first.");
        assert!(
            !e.agent
                .with_world(|w| world::session::is_thawed(w, &p("bo")).unwrap())
        );
    }
}

fn read_result(request: &Value, native: bool) -> Value {
    let raw = list(request).last().unwrap()["content"].as_str().unwrap();
    if native {
        serde_json::from_str(raw).unwrap()
    } else {
        let wrapper: Value =
            serde_json::from_str(raw.strip_prefix("tool_result\n").unwrap()).unwrap();
        wrapper["result"].clone()
    }
}

#[tokio::test]
async fn local_search_open_and_cite_use_the_same_ids_in_both_modes() {
    let mut runs = Vec::new();
    for native in [true, false] {
        let e = env_with(transport(WireApi::Chat, native), |_| {});
        let host = e.agent.with_world(|w| channel::host(w).unwrap());
        let ask = if native { call } else { envelope };
        e.fake.push([
            ask("search", json!({"query":"forge blade","limit":"1"})),
            ask("get_chunk", json!({"ref_id":"[#u3]"})),
            say("A blade.\n[#u3]"),
        ]);
        e.agent
            .send(host, "Please check the forge.", None)
            .await
            .unwrap();
        let sent = e.fake.json();
        let search = read_result(&sent[1], native);
        let opened = read_result(&sent[2], native);
        assert_eq!(search["results"].as_array().unwrap().len(), 1);
        let item = &search["results"][0];
        assert_eq!(item["id"], "u3");
        assert_eq!(item["citation"], "[#u3]");
        assert!(
            item["snippet"].is_string() && item["title"].is_string() && item["source"].is_string()
        );
        assert_eq!(opened["results"][0]["id"], item["id"]);
        assert!(
            opened["results"][0]["text"]
                .as_str()
                .unwrap()
                .contains("hammered")
        );
        assert_eq!(
            e.agent.history(host, None, 1).unwrap()[0].cites[0].chunk_id,
            "u3"
        );
        runs.push((search, opened));
    }
    assert_eq!(runs[0], runs[1]);
}

#[tokio::test]
async fn a_disabled_filter_never_expands_to_the_whole_archive_and_limits_are_checked() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.agent
        .with_world(|w| world::bond::set_mode(w, &p("bo"), world::Mode::Disabled).unwrap());
    e.fake.push([
        call("search", json!({"q":"tea","persons":["bo"]})),
        call("search", json!({"query":"tea","limit":9})),
        say("No results."),
    ]);
    e.agent.send(host, "tea", None).await.unwrap();
    let sent = e.fake.json();
    assert_eq!(read_result(&sent[1], true)["results"], json!([]));
    assert!(read_result(&sent[2], true)["error"].is_string());
}

#[tokio::test]
async fn a_bare_memory_reference_is_never_part_of_the_final_reply() {
    let e = env_with(transport(WireApi::Chat, false), |_| {});
    let d = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Jasmine tea.\n\n#m1")]);
    e.agent.send(d, "what was it?", None).await.unwrap();
    assert_eq!(
        e.agent.history(d, None, 1).unwrap()[0].text.trim(),
        "Jasmine tea."
    );
    assert!(!log_bytes(&e.agent, d).contains("#m1"));
}

#[tokio::test]
async fn a_host_note_cannot_be_invented_or_copied_from_an_earlier_turn() {
    for native in [true, false] {
        let e = env_with(transport(WireApi::Chat, native), |_| {});
        let host = e.agent.with_world(|w| channel::host(w).unwrap());
        let ask = if native { call } else { envelope };
        e.fake.push([
            say("Hello."),
            ask("remember", json!({"text":"a private detail"})),
            say("Nobody."),
            ask("remember", json!({"text":"Call me Oak"})),
            say("Got it."),
        ]);
        e.agent
            .send(host, "Here is a private detail.", None)
            .await
            .unwrap();
        e.agent.send(host, "Who is waiting?", None).await.unwrap();
        assert!(
            e.agent
                .with_world(|w| world::fact::all(w, false).unwrap().is_empty())
        );
        assert!(
            e.fake
                .json()
                .last()
                .unwrap()
                .to_string()
                .contains("expected_verbatim_text")
        );
        e.agent
            .send(host, "Remember this: Call me Oak.", None)
            .await
            .unwrap();
        let facts = e.agent.with_world(|w| world::fact::all(w, false).unwrap());
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].text, "Call me Oak");
    }
}
