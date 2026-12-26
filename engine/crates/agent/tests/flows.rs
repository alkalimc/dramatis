//! The agent's acceptance tests, over a scripted endpoint: the prefix invariant on every
//! kind of log, meta-layer isolation, name substitution and rename rollover, metering,
//! and the persona gate.

mod common;

use api::endpoints::WireApi;
use common::*;
use serde_json::{Value, json};
use world::fact::{self, Audience, NewFact};
use world::{Actor, ChannelId, FactKind, Mode, Origin, Shape, World, bond, channel, settings};

fn rows(agent: &agent::Agent, sql: &str) -> Vec<(String, i64, i64, i64)> {
    agent.with_world(|w| {
        let mut stmt = w.prepare(sql).unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

fn meter(agent: &agent::Agent) -> Vec<(String, i64, i64, i64)> {
    rows(
        agent,
        "SELECT shape, uncached, cached, output FROM meter ORDER BY id",
    )
}

/// The tool the request forces, if it forces one.
fn forced_tool(v: &Value) -> Option<&str> {
    let c = &v["tool_choice"];
    if c["type"] != "function" {
        return None;
    }
    c["function"]["name"].as_str().or(c["name"].as_str())
}

fn body_text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

fn direct(e: &Env, who: &str) -> ChannelId {
    e.agent.open_direct(&p(who)).unwrap()
}

#[tokio::test]
async fn direct_turns_extend_one_prefix_on_every_protocol() {
    for wire in WIRES {
        let e = env(wire);
        let ch = direct(&e, "ann");
        e.fake.push([
            call("search", json!({"query": "forge blade"})),
            say("(Ann looks up) The tea needs cooler water [#u2]."),
            say("Yes."),
            say("Good night."),
        ]);
        e.agent
            .send(ch, "how should I brew jasmine tea?", None)
            .await
            .unwrap();
        e.agent.send(ch, "and the water?", None).await.unwrap();
        e.agent.send(ch, "thanks", None).await.unwrap();
        let bodies = e.fake.bodies();
        assert_eq!(bodies.len(), 4, "{wire:?}");
        assert_prefix_chain(&bodies);
        let json = e.fake.json();
        // Constant shape: model, tools and reasoning identical in every body.
        for v in &json {
            assert_eq!(head(v), head(&json[0]), "{wire:?}");
            assert!(v.get("text").is_none() && v.get("response_format").is_none());
        }
        let seg = segments(&e.agent, ch);
        assert_eq!(seg.len(), 1);
        if wire == WireApi::Responses {
            assert_eq!(json[0]["prompt_cache_key"], format!("sermo-{}", seg[0].id));
        }
        // The reasoning the model produced is replayed with its tool call, in that turn.
        match wire {
            WireApi::Messages => {
                let turn = &list(&json[1])[1];
                assert_eq!(turn["role"], "assistant");
                assert_eq!(turn["content"][0]["type"], "thinking");
                assert_eq!(turn["content"][0]["signature"], "sig-0");
                assert_eq!(turn["content"][1]["type"], "tool_use");
                assert_eq!(list(&json[1])[2]["content"][0]["type"], "tool_result");
                // Blocks A and B end cached prefixes; C and the tail ride the moving one.
                let system = json[0]["system"].as_array().unwrap();
                assert_eq!(system.len(), 3);
                assert!(system[0].get("cache_control").is_some());
                assert!(system[1].get("cache_control").is_some());
                assert!(system[2].get("cache_control").is_none());
                assert!(json[0].get("cache_control").is_some());
            }
            WireApi::Responses => {
                let all = list(&json[1])
                    .iter()
                    .map(Value::to_string)
                    .collect::<String>();
                assert!(all.contains("enc-0"), "the reasoning item goes back");
            }
            WireApi::Chat => {}
        }
        // The shared tool list, not the host's.
        let tools = json[0]["tools"].to_string();
        assert!(tools.contains("request_join") && !tools.contains("find_people"));
        // Replies are stored verbatim, scene line included, with the citation resolved.
        let hist = e.agent.history(ch, None, 10).unwrap();
        let reply = hist.iter().find(|m| m.text.contains("cooler")).unwrap();
        assert_eq!(
            reply.text,
            "(Ann looks up) The tea needs cooler water [#u2]."
        );
        assert_eq!(reply.cites.len(), 1);
        assert_eq!(reply.cites[0].chunk_id, "u2");
        assert!(matches!(
            reply.actions[0],
            api::views::ToolAction::Search { .. }
        ));
        assert_eq!(e.fake.left(), 0);
    }
}

#[tokio::test]
async fn deltas_stream_under_one_message_and_the_final_bytes_are_verbatim() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    // The first stretch of a reply is held back while it could still be boilerplate, so
    // a reply streams in pieces once it is longer than that.
    let long = "Steep it for three minutes, Dr.Doc. ".repeat(16);
    e.fake.push([say(long.trim())]);
    e.agent.send(ch, "tea?", None).await.unwrap();
    let events = e.sink.take();
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            agent::Event::MessageDelta(d) => Some(d.clone()),
            _ => None,
        })
        .collect();
    assert!(deltas.len() >= 2);
    assert!(deltas.iter().all(|d| d.message == deltas[0].message));
    let streamed: String = deltas.iter().map(|d| d.delta.as_str()).collect();
    let added = events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            agent::Event::MessageAdded(m) => Some(m.message.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(added.id, deltas[0].message);
    assert_eq!(added.text, streamed);
    assert!(log_bytes(&e.agent, ch).contains(&serde_json::to_string(&streamed).unwrap()));
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, agent::Event::QuotaChanged(_)))
    );
}

#[tokio::test]
async fn recorded_streams_replay_through_the_agent() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([Reply::Raw(
        include_str!("fixtures/responses_text.sse").into(),
    )]);
    e.agent.send(ch, "evening", None).await.unwrap();
    assert_eq!(meter(&e.agent), [("direct".into(), 200, 8960, 57)]);

    let e = env_with(endpoints(WireApi::Chat, true, None), |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([Reply::Raw(
        include_str!("fixtures/chat_hit_miss.sse").into(),
    )]);
    e.agent.send(ch, "hello", None).await.unwrap();
    assert_eq!(meter(&e.agent), [("direct".into(), 64, 1920, 40)]);
}

#[tokio::test]
async fn material_is_deduplicated_and_nothing_found_is_said_plainly() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([say("a"), say("b"), say("c")]);
    // Nothing earlier in the channel, so the query is this message alone.
    e.agent.send(ch, "zebra quantum", None).await.unwrap();
    let v = &e.fake.json()[0];
    let entry = list(v).last().unwrap().to_string();
    assert!(entry.contains("Nothing came back for this."));
    assert!(!entry.contains("request_join") && cited(&entry) == 0);

    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    e.agent.send(ch, "jasmine tea again", None).await.unwrap();
    let last = body_text(&e.fake.bodies()[2]);
    assert_eq!(last.matches("poured the jasmine tea").count(), 1, "{last}");
    assert!(last.matches("[#u1]").count() >= 2, "repeat shown by id");
}

#[tokio::test]
async fn a_persona_carries_the_rules_and_its_own_lines_and_ignores_the_old_fallback() {
    let e = env(WireApi::Messages);
    let ch = direct(&e, "ann");
    let bo = direct(&e, "bo");
    e.fake.push([say("a"), say("b")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.send(bo, "hello", None).await.unwrap();
    let json = e.fake.json();
    let system = |v: &Value| v["system"].to_string();
    let ann = system(&json[0]);
    assert!(ann.contains("Lines ann has said"), "{ann}");
    assert!(ann.contains("Mind the steam."));
    // The slot some folios still carry is never sent; no lines means no section.
    assert!(!ann.contains("Not sure"));
    assert!(!system(&json[1]).contains("Lines bo has said"));
    // Reply shape and how not knowing is played.
    assert!(
        ann.contains("Follow the latest request for length")
            && ann.contains("every reply with a question")
    );
    assert!(ann.contains("never talk about whether they have evidence"));
}

#[tokio::test]
async fn low_confidence_sends_the_top_passages_marked_as_possibly_unrelated() {
    let mut weak = retrieve();
    weak.confidence.low_top1 = 1000.0;
    weak.confidence.high_top1 = 1000.0;
    let e = env_retrieving(endpoints(WireApi::Chat, true, None), weak, |c| {
        c.agent.retrieve.low_hits = 1
    });
    let ch = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(entry.contains("may be unrelated"), "{entry}");
    assert!(entry.contains("poured the jasmine tea"), "{entry}");
    assert!(!entry.contains("nothing reliable") && !entry.contains("request_join"));
    // Only `low_hits` passages, without neighbours.
    assert_eq!(cited(&entry), 1, "{entry}");
}

#[tokio::test]
async fn wrapup_is_refused_in_an_ordinary_turn() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake
        .push([call("wrapup", json!({"facts": []})), say("ok")]);
    e.agent.send(ch, "hi", None).await.unwrap();
    let log = log_bytes(&e.agent, ch);
    assert!(log.contains("wrapup is only for closing a conversation."));
    assert!(
        e.agent
            .with_world(|w| fact::all(w, true).unwrap())
            .is_empty()
    );
}

#[tokio::test]
async fn wrapup_uses_json_when_a_native_tool_cannot_be_forced() {
    for wire in [WireApi::Responses, WireApi::Chat] {
        let e = env_with(endpoints(wire, false, None), |_| {});
        let ch = direct(&e, "ann");
        let doc = json!({
            "facts": [{"kind": "fact", "text": "Prefers jasmine tea", "due": null}],
            "hurt": null,
            "summary": null,
        });
        e.fake.push([say("Noted."), say(&doc.to_string())]);
        e.agent
            .send(ch, "Do you have jasmine tea?", None)
            .await
            .unwrap();
        e.agent.wrapup(ch).await.unwrap();
        let sent = e.fake.json();
        assert_eq!(sent.len(), 2, "{wire:?}");
        assert!(
            sent[0]["tools"].is_array(),
            "normal turns keep native tools"
        );
        assert!(!sent[0]["tools"].to_string().contains("wrapup"));
        let close = &sent[1];
        assert!(close.get("stream").is_none());
        assert!(close.get("tools").is_none() && close.get("tool_choice").is_none());
        let schema = match wire {
            WireApi::Responses => &close["text"]["format"]["schema"],
            WireApi::Chat => &close["response_format"]["json_schema"]["schema"],
            WireApi::Messages => unreachable!(),
        };
        assert!(
            schema["properties"]["facts"].is_object(),
            "{wire:?}: {close}"
        );
        assert!(
            list(close)
                .last()
                .unwrap()
                .to_string()
                .contains("JSON object")
        );
        let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].kind, FactKind::Fact);
        assert_eq!(facts[0].text, "Prefers jasmine tea");
    }
}

#[tokio::test]
async fn on_the_messages_protocol_the_wrapup_is_asked_in_words() {
    // Messages keeps `tool_choice` at `auto`. A reply without the call writes nothing.
    let e = env_with(endpoints(WireApi::Messages, false, None), |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([say("hi"), say("Nothing to add.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert_prefix_chain(&e.fake.bodies());
    let v = &e.fake.json()[1];
    assert_eq!(v["tool_choice"]["type"], "auto");
    assert!(list(v).last().unwrap().to_string().contains("wrapup call"));
    assert!(
        e.agent
            .with_world(|w| fact::all(w, false).unwrap())
            .is_empty()
    );
    e.fake.push([
        say("again"),
        call(
            "wrapup",
            json!({"facts": [{"kind": "fact", "text": "Likes tea"}]}),
        ),
    ]);
    e.agent.send(ch, "more", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
        1
    );
}

#[tokio::test]
async fn wrapup_closes_the_conversation_on_its_own_log() {
    for wire in WIRES {
        wrapup_closes(wire).await;
    }
}

async fn wrapup_closes(wire: WireApi) {
    let e = env(wire);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("See you tomorrow at nine."),
        call(
            "wrapup",
            json!({"facts": [{"kind": "plan", "text": "Tea tomorrow", "due": "2026-03-11T09:00"},
                             {"kind": "fact", "text": "Prefers green tea"}],
                   "hurt": {"quote": "you are useless"}}),
        ),
    ]);
    e.agent
        .send(ch, "tea tomorrow at nine? you are useless", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let bodies = e.fake.bodies();
    assert_prefix_chain(&bodies);
    let v = &e.fake.json()[1];
    assert_eq!(
        forced_tool(v),
        (wire != WireApi::Messages).then_some("wrapup")
    );
    assert_eq!(head(v), head(&e.fake.json()[0]));
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert_eq!(facts.len(), 3);
    assert!(
        facts
            .iter()
            .any(|f| f.kind == FactKind::Plan && f.due.is_some())
    );
    let trust = e
        .agent
        .with_world(|w| bond::user_bond(w, &p("ann")).unwrap().trust);
    assert!(trust < 100, "the hurt took trust");
}

#[tokio::test]
async fn the_wrapup_shows_the_memories_already_held_after_the_cached_prefix() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        fact::write(
            w,
            &NewFact::new(
                Actor::User,
                Audience::Participants(ch),
                FactKind::Event,
                "Made a lantern together.",
            ),
            T0 - 1000,
        )
        .unwrap();
    });
    e.fake
        .push([say("Mm."), call("wrapup", json!({"facts": []}))]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.with_world(|w| {
        let held = |who: Actor, aud, text: &str| {
            fact::write(w, &NewFact::new(who, aud, FactKind::Fact, text), T0).unwrap();
        };
        held(
            Actor::User,
            Audience::Own(p("ann")),
            "ann holds a jasmine habit",
        );
        held(
            Actor::User,
            Audience::Own(p("bob")),
            "bob holds a mint habit",
        );
    });
    e.agent.wrapup(ch).await.unwrap();
    let bodies = e.fake.bodies();
    assert_prefix_chain(&bodies);
    let last = String::from_utf8(bodies.last().unwrap().clone()).unwrap();
    assert!(last.contains("Memories already held"));
    assert!(last.contains("ann holds a jasmine habit"));
    assert_eq!(last.matches("Made a lantern together.").count(), 1);
    assert!(!last.contains("bob holds a mint habit"));
}

#[tokio::test]
async fn material_past_the_threshold_rolls_over_after_a_wrapup() {
    for wire in WIRES {
        rolls_over(wire).await;
    }
}

#[tokio::test]
async fn a_per_request_model_does_not_roll_for_material_and_records_no_points() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].billing = Some(api::endpoints::Billing::Request);
    let e = env_with(ep, |c| c.agent.roll.k = 10.0);
    let ch = direct(&e, "ann");
    e.fake.push([say("Cooler water."), say("Again: cooler.")]);
    e.agent
        .send(ch, "how should I brew jasmine tea?", None)
        .await
        .unwrap();
    e.agent.send(ch, "and once more?", None).await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 1);
    assert_eq!(e.fake.bodies().len(), 2, "no wrap-up call either");
    let points: f64 = e.agent.with_world(|w| {
        w.query_row("SELECT SUM(points) FROM meter", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(points, 0.0);
    let calls: i64 = e.agent.with_world(|w| {
        w.query_row("SELECT COUNT(*) FROM meter", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(calls, 2);
    let requests: i64 = e.agent.with_world(|w| {
        w.query_row("SELECT SUM(requests) FROM meter", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(requests, 2, "each call is flagged for the hourly window");
}

#[tokio::test]
async fn emulated_tools_are_left_out_of_every_turn() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        call(
            "wrapup",
            json!({"facts": [], "summary": "They talked about tea."}),
        ),
    ]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let json = e.fake.json();
    assert!(json[0].get("tools").is_none() && json[0].get("tool_choice").is_none());
    // The wrap-up asks for structured output instead.
    assert!(json[1].get("tools").is_none() && json[1].get("tool_choice").is_none());
    assert!(json[1].get("response_format").is_none());
}

#[tokio::test]
async fn an_emulated_wrapup_written_as_a_text_block_still_counts() {
    // The fence opening may be missing, and the block may sit after some words.
    for block in [
        "```tool_call\n{BODY}\n```",
        "tool_call\n{BODY}\n```",
        "Noted.\n```tool_call\n{BODY}\n```",
    ] {
        let mut ep = endpoints(WireApi::Chat, true, None);
        ep.profiles[0].models[0].native_tools = Some(false);
        let e = env_with(ep, |_| {});
        let ch = direct(&e, "ann");
        let body = json!({"name": "wrapup", "arguments": {"facts": [
            {"kind": "fact", "text": "The user likes jasmine tea.", "due": null}
        ], "hurt": null, "summary": null}});
        e.fake.push([
            say("Cooler water."),
            say(&block.replace("{BODY}", &body.to_string())),
        ]);
        e.agent
            .send(ch, "how should I brew tea?", None)
            .await
            .unwrap();
        e.agent.wrapup(ch).await.unwrap();
        let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
        assert_eq!(facts.len(), 1, "{block}");
    }
}

#[tokio::test]
async fn an_emulated_wrapup_asks_for_json_and_applies_it() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let ch = direct(&e, "ann");
    let doc = json!({"facts": [
        {"kind": "fact", "text": "The user likes jasmine tea.", "due": null}
    ], "hurt": null, "summary": null});
    e.fake.push([say("Cooler water."), say(&doc.to_string())]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let mut sent = e.fake.json();
    let last = sent.pop().unwrap();
    // Text transports only require ordinary completion support.
    assert_eq!(sent[0]["stream"], true);
    assert_eq!(last["stream"], true);
    assert!(last.get("tools").is_none() && last.get("tool_choice").is_none());
    assert!(last.get("response_format").is_none());
    // The closing line asks out of character and names no note-taking.
    let ask = list(&last).last().unwrap().to_string();
    assert!(ask.contains("JSON object") && !ask.contains("note") && !ask.contains("save"));
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
        1
    );
}

#[tokio::test]
async fn a_text_wrapup_needs_only_a_plain_completion_on_every_wire() {
    for wire in WIRES {
        let mut ep = endpoints(wire, true, None);
        ep.profiles[0].models[0].native_tools = Some(false);
        let e = env_with(ep, |_| {});
        let ch = direct(&e, "ann");
        let doc = json!({"facts": [
            {"kind": "fact", "text": "The user likes jasmine tea.", "due": null}
        ], "hurt": null, "summary": null});
        e.fake.push([say("Cooler water."), say(&doc.to_string())]);
        e.agent.send(ch, "hi", None).await.unwrap();
        e.agent.wrapup(ch).await.unwrap();
        let sent = e.fake.json();
        assert_eq!(sent[0].get("stream"), Some(&json!(true)), "{wire:?}");
        assert_eq!(sent[1]["stream"], true, "{wire:?}");
        assert_eq!(
            e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
            1,
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn an_emulated_wrapup_in_prose_records_nothing() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        say("* **Event**: tea.\n* **State**: calm."),
    ]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert!(
        e.agent
            .with_world(|w| fact::all(w, false).unwrap())
            .is_empty()
    );
}

/// The reply a proxy that ignores the schema gave: fenced, with the right keys.
const FENCED: &str = "```json\n{\n  \"facts\": [\n    {\"kind\": \"plan\", \"text\": \"The host reviews the supply requests.\", \"due\": \"2031-04-02T15:00\"},\n    {\"kind\": \"plan\", \"text\": \"The host walks the deck with the user.\", \"due\": \"tomorrow afternoon\"}\n  ],\n  \"summary\": \"Paperwork done.\"\n}\n```";

/// The reply that invented its own field names.
const INVENTED: &str = "```json\n{\n  \"summary\": \"Paperwork done.\",\n  \"appointments\": [\n    {\"date\": \"tomorrow\", \"time\": \"15:00\", \"content\": \"Review the requests\"}\n  ]\n}\n```";

fn emulated_env() -> (Env, ChannelId) {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let ch = direct(&e, "ann");
    (e, ch)
}

#[tokio::test]
async fn a_fenced_wrapup_document_writes_its_facts_and_keeps_an_unparsable_due() {
    let (e, ch) = emulated_env();
    e.fake.push([say("Cooler water."), say(FENCED)]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert_eq!(facts.len(), 2);
    let texts: Vec<_> = facts.iter().map(|f| f.text.as_str()).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("deck") && t.contains("tomorrow afternoon"))
    );
}

#[tokio::test]
async fn a_wrapup_with_invented_field_names_writes_nothing() {
    let (e, ch) = emulated_env();
    e.fake.push([say("Cooler water."), say(INVENTED)]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert!(
        e.agent
            .with_world(|w| fact::all(w, false).unwrap())
            .is_empty()
    );
}

#[tokio::test]
async fn the_emulated_wrapup_line_shows_the_schema_keys() {
    let (e, ch) = emulated_env();
    e.fake.push([say("Cooler water."), say("{}")]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let last = e.fake.json().pop().unwrap();
    let ask = list(&last).last().unwrap().to_string();
    for key in ["facts", "kind", "text", "due", "hurt", "quote", "summary"] {
        assert!(ask.contains(&format!("\\\"{key}\\\"")), "{key}: {ask}");
    }
    assert!(ask.contains("fact|plan|event"));
}

#[tokio::test]
async fn the_native_wrapup_line_carries_no_example() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("Cooler water."), say("ok")]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let last = e.fake.json().pop().unwrap();
    let ask = list(&last).last().unwrap().to_string();
    assert!(ask.contains("wrapup call") && !ask.contains("fact|plan|event"));
}

#[tokio::test]
async fn a_native_endpoint_still_forces_the_wrapup_tool() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        call(
            "wrapup",
            json!({"facts": [{"kind": "fact", "text": "Likes tea"}]}),
        ),
    ]);
    e.agent.send(ch, "hi", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let last = e.fake.json().pop().unwrap();
    assert_eq!(forced_tool(&last), Some("wrapup"));
    assert!(last.get("response_format").is_none());
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
        1
    );
}

#[tokio::test]
async fn a_text_block_is_not_a_call_on_a_native_endpoint() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let body = json!({"name": "wrapup", "arguments": {"facts": [
        {"kind": "fact", "text": "The user likes jasmine tea.", "due": null}
    ], "hurt": null, "summary": null}});
    e.fake.push([
        say("Cooler water."),
        say(&format!("```tool_call\n{body}\n```")),
    ]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert!(
        e.agent
            .with_world(|w| fact::all(w, false).unwrap())
            .is_empty()
    );
}

/// An endpoint's canned error, as one of many wordings.
const REFUSAL: &str =
    "I'm having a hard time fulfilling your request. Can I help you with something else instead?";

fn shown_text(e: &Env) -> String {
    format!("{:?}", e.sink.take())
}

#[tokio::test]
async fn a_canned_refusal_is_retried_once_and_never_shown_or_kept() {
    let e = env_cjk(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say(REFUSAL), say("Cooler water.")]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    let hist = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(hist.last().unwrap().text, "Cooler water.");
    assert!(!shown_text(&e).contains("hard time"));
    assert!(!log_bytes(&e.agent, ch).contains("hard time"));
    // Both calls were paid.
    assert_eq!(meter(&e.agent).len(), 2);
}

#[tokio::test]
async fn a_repeated_refusal_fails_the_turn_and_leaves_a_line_in_the_log() {
    let e = env_cjk(WireApi::Chat);
    let ch = direct(&e, "ann");
    // Worded differently each time.
    e.fake.push([
        say(REFUSAL),
        say("I encountered an error doing what you asked. Could you try again?"),
    ]);
    let err = e
        .agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap_err();
    assert!(matches!(err, agent::error::Error::Refused));
    let hist = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(hist.len(), 1);
    let shown = shown_text(&e);
    assert!(!shown.contains("hard time"));
    assert!(shown.contains("Failed") && shown.contains("Refused"));
    assert!(!log_bytes(&e.agent, ch).contains("hard time"));
    assert!(!log_bytes(&e.agent, ch).contains("encountered"));
    assert_eq!(meter(&e.agent).len(), 2);
    // Both answers are in the diagnostics log, with who and which model, but not the prompt.
    let log = std::fs::read_to_string(e._dir.0.join("logs/sermo.log")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("what=refused channel="));
    assert!(log.contains("speaker=ann model=p/"));
    assert!(log.contains("hard time") && log.contains("encountered an error"));
    assert!(!log.contains("brew tea"));
}

#[tokio::test]
async fn the_second_try_after_a_refusal_goes_without_the_passages() {
    let e = env_cjk(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say(REFUSAL), say("Cooler water.")]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    let bodies = e.fake.json();
    assert_eq!(bodies.len(), 2);
    let last = |v: &Value| list(v).last().unwrap().to_string();
    assert!(
        last(&bodies[0]).contains("[#u"),
        "the first try carries passages"
    );
    assert!(!last(&bodies[1]).contains("[#u"), "the second does not");
    assert!(last(&bodies[1]).contains("brew tea"));
    // The log keeps them, for the turns after.
    assert!(log_bytes(&e.agent, ch).contains("[#u"));
}

#[tokio::test]
async fn short_replies_and_replies_in_cjk_text_are_not_boilerplate() {
    let e = env_cjk(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake
        .push([say("OK."), say("Fine, \u{597d}\u{7684}. I will see to it.")]);
    e.agent.send(ch, "tea?", None).await.unwrap();
    e.agent.send(ch, "and then?", None).await.unwrap();
    let hist = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(hist[1].text, "OK.");
    assert_eq!(
        hist.last().unwrap().text,
        "Fine, \u{597d}\u{7684}. I will see to it."
    );
    assert_eq!(meter(&e.agent).len(), 2);
}

#[tokio::test]
async fn a_name_alone_and_a_long_english_answer_are_not_held_as_boilerplate() {
    let e = env_cjk(WireApi::Chat);
    let ch = direct(&e, "ann");
    let long = "The steel comes from the northern hold, where it is smelted twice and \
                then folded by hand before it is ever sent south to the forge, and the \
                forge keeps the finished blades in a locked room until the buyer comes.";
    assert!(long.chars().count() > 200);
    e.fake.push([say("Ann Lee."), say(long)]);
    e.agent.send(ch, "who is it?", None).await.unwrap();
    e.agent.send(ch, "and the steel?", None).await.unwrap();
    let hist = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(hist[1].text, "Ann Lee.");
    assert_eq!(hist.last().unwrap().text, long);
    assert_eq!(meter(&e.agent).len(), 2);
}

#[tokio::test]
async fn an_english_corpus_keeps_english_replies_no_rule_matches() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let plain = "Cooler water works better, and a little patience.";
    e.fake.push([say(plain)]);
    e.agent
        .send(ch, "how should I brew tea?", None)
        .await
        .unwrap();
    assert_eq!(
        e.agent.history(ch, None, 10).unwrap().last().unwrap().text,
        plain
    );
}

#[tokio::test]
async fn a_rate_limit_keeps_the_message_and_the_host_says_so() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake
        .push([Reply::Limited(Some(3600)), say("Cooler water.")]);
    let posted = e.agent.post(ch, "how should I brew tea?", None).unwrap();
    let err = e.agent.respond(posted.clone()).await.unwrap_err();
    assert!(matches!(
        err,
        agent::Error::RateLimited {
            retry_after: Some(3600)
        }
    ));
    assert!(err.to_string().contains("rate limited"));
    // The message stays, and the host says why nothing came back.
    let hist = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(hist.len(), 1);
    assert!(
        e.sink
            .take()
            .iter()
            .any(|ev| format!("{ev:?}").contains("rate limited"))
    );
    // Asking again goes through.
    e.agent.respond(posted).await.unwrap();
    assert_eq!(e.agent.history(ch, None, 10).unwrap().len(), 2);
}

async fn rolls_over(wire: WireApi) {
    let e = env_with(endpoints(wire, true, None), |c| c.agent.roll.k = 10.0);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        call(
            "wrapup",
            json!({"facts": [], "summary": "They talked about brewing tea."}),
        ),
        say("Again: cooler."),
    ]);
    e.agent
        .send(ch, "how should I brew jasmine tea?", None)
        .await
        .unwrap();
    e.agent.send(ch, "and once more?", None).await.unwrap();
    let segs = segments(&e.agent, ch);
    assert_eq!(segs.len(), 2);
    let bodies = e.fake.bodies();
    assert_eq!(bodies.len(), 3);
    // The wrap-up extends the old segment; the new segment starts again with A and B.
    assert_prefix_chain(&bodies[..2]);
    assert_eq!(segs[0].prefix_a, segs[1].prefix_a);
    assert_eq!(segs[0].prefix_b, segs[1].prefix_b);
    let c = body_text(&segs[1].prefix_c);
    assert!(c.contains("They talked about brewing tea."));
    assert!(
        c.contains("how should I brew jasmine tea?"),
        "the tail carries over"
    );
    assert!(
        !c.contains("once more"),
        "the new turn is appended, not carried"
    );
    let json = e.fake.json();
    if wire == WireApi::Responses {
        assert_eq!(json[1]["prompt_cache_key"], format!("sermo-{}", segs[0].id));
        assert_eq!(json[2]["prompt_cache_key"], format!("sermo-{}", segs[1].id));
    }
    // A, B, C, the new turn; the messages protocol keeps the blocks apart.
    let blocks = if wire == WireApi::Messages { 0 } else { 3 };
    assert_eq!(list(&json[2]).len(), blocks + 1);
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["direct", "wrapup", "direct"]);
}

/// A memory in the opening block says on which day it was written, an event on which day it
/// happened; both name the date, never a relative day that would go stale in a cached block.
#[tokio::test]
async fn memories_and_events_in_the_opening_block_carry_their_dates() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        let own = || Audience::Own(p("ann"));
        for (kind, text) in [
            (FactKind::Fact, "ann keeps a jasmine habit"),
            (FactKind::Event, "ann and Doc shared a pot of tea"),
        ] {
            fact::write(w, &NewFact::new(Actor::User, own(), kind, text), T0).unwrap();
        }
    });
    e.fake.push([say("Mm.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let c = body_text(&segments(&e.agent, ch)[0].prefix_c);
    assert!(
        c.contains("ann keeps a jasmine habit (noted 2026-03-10 Tuesday)"),
        "{c}"
    );
    assert!(
        c.contains("ann and Doc shared a pot of tea (happened 2026-03-10 Tuesday)"),
        "{c}"
    );
    assert!(!c.contains("yesterday"), "{c}");
}

/// After a roll the carried lines say when they were said and the summary says what span of
/// time it covers, in absolute dates; the old segment's bytes are untouched.
#[tokio::test]
async fn a_rolled_segment_dates_its_recent_lines_and_its_summary() {
    // This fixture rolls for accumulated material after the 80 KB turn.
    let e = env_with(endpoints(WireApi::Chat, true, Some(64_000)), |c| {
        c.agent.roll.k = 1000.0
    });
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        say("Yes, once more."),
        call(
            "wrapup",
            json!({"facts": [], "summary": "They talked about brewing tea."}),
        ),
        say("Again: cooler."),
    ]);
    e.agent
        .send(ch, "how should I brew jasmine tea?", None)
        .await
        .unwrap();
    e.clock.advance(26 * 3_600_000 + 15 * 60_000);
    let long = format!("and once more? {}", "tea ".repeat(20_000));
    e.agent.send(ch, &long, None).await.unwrap();
    e.clock.advance(3_600_000);
    e.agent.send(ch, "one last time", None).await.unwrap();
    let segs = segments(&e.agent, ch);
    assert_eq!(segs.len(), 2);
    let c = body_text(&segs[1].prefix_c);
    assert!(
        c.len() < 10_000 && c.contains('…'),
        "the huge turn was clipped"
    );
    assert!(
        e.agent
            .history(ch, None, 10)
            .unwrap()
            .iter()
            .any(|m| m.text == long)
    );
    // Each carried line follows the moment it was said.
    assert!(
        c.contains("[2026-03-10 Tuesday 12:00]\nDoc: how should I brew jasmine tea?"),
        "{c}"
    );
    assert!(
        c.contains("[2026-03-11 Wednesday 14:15]\nDoc: and once more? tea"),
        "{c}"
    );
    // The summary names the span the old segment covered.
    assert!(
        c.contains("Earlier in this conversation (2026-03-10 Tuesday 12:00 to 2026-03-11 Wednesday 14:15): They talked about brewing tea."),
        "{c}"
    );
}

#[tokio::test]
async fn a_context_near_the_window_rolls_over() {
    let e = env_with(endpoints(WireApi::Responses, true, Some(200)), |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([
        say("one"),
        call("wrapup", json!({"facts": [], "summary": "s"})),
        say("two"),
    ]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.send(ch, "hello again", None).await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 2);
}

#[tokio::test]
async fn groups_share_one_log_address_one_person_and_interject_at_most_once() {
    for wire in WIRES {
        group_log(wire).await;
    }
}

async fn group_log(wire: WireApi) {
    let e = env(wire);
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("smithing"))
        .unwrap();
    e.fake
        .push([say("Bo: steel from the north."), say("Ann: and tea after.")]);
    // Frozen group: only the addressed person answers.
    e.agent
        .send(g, "where does the forge blade steel come from?", None)
        .await
        .unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
    let first = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(first.contains("bo answers."), "{first}");

    // Enabled group with enabled members: one interjection, never two.
    e.agent.with_world(|w| {
        channel::set_mode(w, g, Mode::Enabled).unwrap();
        bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap();
        bond::set_mode(w, &p("bo"), Mode::Enabled).unwrap();
    });
    e.fake.push([say("Ann: by name."), say("Bo: a line.")]);
    e.agent
        .send(g, "ann, jasmine tea at the forge blade?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 3);
    let named = list(&json[1]).last().unwrap().to_string();
    assert!(
        named.contains("ann answers."),
        "named person first: {named}"
    );
    let inter = list(&json[2]).last().unwrap().to_string();
    assert!(inter.contains("bo may add one line."), "{inter}");
    assert_prefix_chain(&e.fake.bodies());
    // Both personas in one prefix.
    let segs = segments(&e.agent, g);
    let b = body_text(&segs[0].prefix_b);
    assert!(b.contains("You are ann.") && b.contains("You are bo."));
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["group", "group", "interject"]);
}

#[tokio::test]
async fn a_message_to_everyone_gets_a_round_of_replies_in_order() {
    let e = env(WireApi::Chat);
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    // The group and both members are frozen: speaking to everyone still reaches both.
    e.fake
        .push([say("Ann: good morning."), say("Bo: morning.")]);
    e.agent
        .send(g, "good morning everyone", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 2);
    let second = list(&json[1]).last().unwrap().to_string();
    assert!(
        second.contains("answers too, after the others."),
        "{second}"
    );
    assert_prefix_chain(&e.fake.bodies());
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["group", "interject"]);

    // Someone named in the same message still answers first.
    e.fake.push([say("Bo: first."), say("Ann: then me.")]);
    e.agent
        .send(g, "bo, and everyone, how are you?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 4);
    assert!(
        list(&json[2])
            .last()
            .unwrap()
            .to_string()
            .contains("bo answers.")
    );
}

#[tokio::test]
async fn the_cap_a_named_question_and_disabled_members_bound_the_round() {
    // Cap of one: the addressed member alone.
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.group.collective_max = 1;
    });
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([say("Ann: hello.")]);
    e.agent.send(g, "hello everyone", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);

    // A named question in a frozen group keeps today's single reply.
    let e = env(WireApi::Chat);
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([say("Bo: steel.")]);
    e.agent
        .send(g, "bo, where is the steel from?", None)
        .await
        .unwrap();
    assert_eq!(e.fake.bodies().len(), 1);

    // A disabled member never speaks, even when everyone is addressed.
    let e = env(WireApi::Chat);
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent
        .with_world(|w| bond::set_mode(w, &p("bo"), Mode::Disabled).unwrap());
    e.fake.push([say("Ann: hello.")]);
    e.agent.send(g, "hello everyone", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
}

#[tokio::test]
async fn a_round_stops_when_the_quota_band_closes_unprompted_speech() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.world.quota.quiet_at = 0.0;
    });
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([say("Ann: hello."), say("Bo: hi.")]);
    e.agent.send(g, "hello everyone", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1, "the extra turn is unprompted");
}

fn classifying(max: u32) -> Env {
    env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.group.classify = true;
        c.agent.group.collective_max = max;
    })
}

fn three(e: &Env) -> world::ChannelId {
    e.agent
        .create_group(&[p("ann"), p("bo"), p("dee")], None)
        .unwrap()
}

#[tokio::test]
async fn the_model_names_the_audience_and_the_cap_bounds_the_round() {
    // "all": everyone speaks, after one small request outside the group's log.
    let e = classifying(5);
    let g = three(&e);
    e.fake.push([
        say(r#"{"addressed": ["all"]}"#),
        say("one"),
        say("two"),
        say("three"),
    ]);
    e.agent.send(g, "what a fine morning", None).await.unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 4);
    let asked = json[0].to_string();
    assert!(
        asked.contains("Decide who") && asked.contains("json_schema"),
        "{asked}"
    );
    assert!(!asked.contains("You are ann."), "outside the group log");
    assert_prefix_chain(&e.fake.bodies()[1..]);

    // The cap is a hard bound on speakers.
    let e = classifying(2);
    let g = three(&e);
    e.fake
        .push([say(r#"{"addressed": ["all"]}"#), say("one"), say("two")]);
    e.agent.send(g, "what a fine morning", None).await.unwrap();
    assert_eq!(e.fake.json().len(), 3);

    // One member named by the model: one reply, no round.
    let e = classifying(5);
    let g = three(&e);
    e.fake
        .push([say(r#"{"addressed": ["bo"]}"#), say("Bo here.")]);
    e.agent.send(g, "what a fine morning", None).await.unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 2);
    assert!(
        list(&json[1])
            .last()
            .unwrap()
            .to_string()
            .contains("bo answers.")
    );

    // Two of three, the disabled one never among them.
    let e = classifying(5);
    let g = three(&e);
    e.agent
        .with_world(|w| bond::set_mode(w, &p("dee"), Mode::Disabled).unwrap());
    e.fake
        .push([say(r#"{"addressed": ["bo", "dee"]}"#), say("Bo here.")]);
    e.agent.send(g, "what a fine morning", None).await.unwrap();
    assert_eq!(e.fake.json().len(), 2);
}

#[tokio::test]
async fn an_unusable_audience_answer_falls_back_to_the_plain_rule() {
    let e = classifying(5);
    let g = three(&e);
    e.fake.push([say("no idea"), say("Ann: cooler water.")]);
    e.agent
        .send(g, "how should the jasmine tea be brewed?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 2);
    assert!(
        list(&json[1])
            .last()
            .unwrap()
            .to_string()
            .contains("ann answers.")
    );

    // A failed request does the same, and the user's turn still gets its reply.
    let e = classifying(5);
    let g = three(&e);
    e.fake
        .push([Reply::Fail("boom".into()), say("Ann: cooler water.")]);
    e.agent
        .send(g, "how should the jasmine tea be brewed?", None)
        .await
        .unwrap();
    assert!(
        e.fake
            .json()
            .last()
            .unwrap()
            .to_string()
            .contains("ann answers.")
    );

    // One member named, no collective word: no extra request at all.
    let e = classifying(5);
    let g = three(&e);
    e.fake.push([say("Bo here.")]);
    e.agent.send(g, "bo, how are you?", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
}

#[tokio::test]
async fn a_colleague_gets_one_isolated_question_and_leaves_the_roster_unchanged() {
    for wire in WIRES {
        for group in [false, true] {
            let e = env(wire);
            let ch = if group {
                e.agent.create_group(&[p("ann"), p("dee")], None).unwrap()
            } else {
                direct(&e, "ann")
            };
            let members = || {
                e.agent
                    .with_world(|w| channel::get(w, ch).unwrap().participants)
            };
            let before = members();
            e.fake.push([
                say("EARLIER_ANSWER"),
                call("request_join", json!({"topic": "forge blade steel"})),
                say("Bo here: northern steel."),
            ]);
            e.agent
                .send(ch, "ann, EARLIER_QUESTION", None)
                .await
                .unwrap();
            let question = "ann, who knows about blades?";
            e.agent.send(ch, question, None).await.unwrap();
            let bodies = e.fake.bodies();
            assert_eq!(bodies.len(), 3, "{wire:?}, group={group}");
            assert_prefix_chain(&bodies[..2]);
            let requests = e.fake.json();
            let owner = requests[1].to_string();
            assert!(owner.contains("EARLIER_QUESTION") && owner.contains("EARLIER_ANSWER"));
            assert_guest_request(&requests[2], question);
            let segs = segments(&e.agent, ch);
            assert_eq!(segs.len(), 1);
            assert!(!body_text(&segs[0].prefix_b).contains("You are bo."));
            let log = log_bytes(&e.agent, ch);
            assert!(log.contains("Bo here: northern steel."));
            assert!(!log.contains("You are bo."));
            assert_eq!(members(), before);
            assert!(
                e.agent
                    .with_world(|w| world::session::current(w, ch, &p("bo")).unwrap().is_none())
            );
        }
    }
}

fn assert_guest_request(request: &Value, question: &str) {
    let body = request.to_string();
    assert!(body.contains("You are bo."), "{body}");
    assert!(request.get("tools").is_none() && request.get("tool_choice").is_none());
    let turns: Vec<_> = list(request)
        .iter()
        .filter(|m| m["role"] != "system")
        .collect();
    assert_eq!(turns.len(), 1, "{body}");
    assert_eq!(turns[0]["role"], "user");
    assert!(turns[0].to_string().contains(question), "{body}");
    for denied in [
        "You are ann.",
        "You are dee.",
        "EARLIER_QUESTION",
        "EARLIER_ANSWER",
        "request_join",
    ] {
        assert!(!body.contains(denied), "{body}");
    }
}

#[tokio::test]
async fn the_owner_is_addressed_again_after_a_colleague_answered() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    // The owner says nothing before handing over.
    e.fake.push([
        call("request_join", json!({"topic": "forge blade steel"})),
        say("Bo here: northern steel."),
    ]);
    e.agent
        .send(ch, "who knows about blades?", None)
        .await
        .unwrap();
    let texts: Vec<String> = e
        .agent
        .history(ch, None, 10)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(
        texts,
        ["who knows about blades?", "Bo here: northern steel."],
        "no empty bubble from the owner"
    );
    e.fake.push([say("Ann again.")]);
    e.agent.send(ch, "and you, ann?", None).await.unwrap();
    let entry = list(&e.fake.json()[2]).last().unwrap().to_string();
    assert!(entry.contains("ann answers."), "{entry}");
    // Once the owner has spoken, the next turn needs no reminder.
    e.fake.push([say("Still ann.")]);
    e.agent.send(ch, "thanks", None).await.unwrap();
    let entry = list(&e.fake.json()[3]).last().unwrap().to_string();
    assert!(!entry.contains("ann answers."), "{entry}");
}

#[tokio::test]
async fn a_weak_match_does_not_pull_anyone_in() {
    // Every score in this small corpus is below the bar for a clear answer.
    let mut weak = retrieve();
    weak.confidence.low_top1 = 1000.0;
    weak.confidence.high_top1 = 1000.0;
    let e = env_retrieving(endpoints(WireApi::Chat, true, None), weak, |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([
        call("request_join", json!({"topic": "forge blade steel"})),
        say("Nobody came."),
    ]);
    e.agent.send(ch, "someone?", None).await.unwrap();
    assert!(log_bytes(&e.agent, ch).contains("Nobody suitable is available."));
    let ch_now = e.agent.with_world(|w| channel::get(w, ch).unwrap());
    assert!(!ch_now.has(&Actor::Person(p("bo"))));
}

#[tokio::test]
async fn the_host_has_its_own_log_tools_and_authorised_actions() {
    for wire in WIRES {
        host_log(wire).await;
    }
}

async fn host_log(wire: WireApi) {
    let e = env(wire);
    // A birthday is news only for someone the user has talked to.
    let ann = direct(&e, "ann");
    e.agent.with_world(|w| {
        world::message::append(w, ann, &Actor::User, "hello", None, None, T0).unwrap();
    });
    // First open: the host's welcome is pre-written, so no model call is made.
    let out = e.agent.presence(true).await.unwrap();
    assert!(out.host_spoke && e.fake.bodies().is_empty());
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    assert!(
        e.agent.history(host, None, 5).unwrap()[0]
            .text
            .contains("Welcome")
    );

    // A harness turn of the host's: a tool call it attempts is refused.
    e.clock.advance(31 * 60_000);
    e.fake.push([
        call(
            "set_mode",
            json!({"target_kind": "person", "target": "ann", "mode": "enabled"}),
        ),
        say("Nothing to change."),
    ]);
    let out = e.agent.presence(false).await.unwrap();
    // The turn has room to call a tool and then write its line.
    assert!(out.host_spoke);
    assert_eq!(
        e.agent.with_world(|w| bond::mode(w, &p("ann")).unwrap()),
        Mode::Frozen
    );
    assert!(log_bytes(&e.agent, host).contains("Only when Doc asks for it."));
    match wire {
        WireApi::Messages => assert_eq!(e.fake.json()[0]["tool_choice"]["type"], "auto"),
        _ => assert_eq!(e.fake.json()[0]["tool_choice"], "auto"),
    }

    // The user's own turn may.
    e.fake.push([
        call(
            "set_mode",
            json!({"target_kind": "person", "target": "ann", "mode": "enabled"}),
        ),
        say("Ann is enabled."),
    ]);
    e.agent.send(host, "please enable ann", None).await.unwrap();
    assert_eq!(
        e.agent.with_world(|w| bond::mode(w, &p("ann")).unwrap()),
        Mode::Enabled
    );

    // The digest line (ann's birthday) was the first turn's entry, on the same log, and is
    // not announced again.
    e.clock.advance(31 * 60_000);
    let out = e.agent.presence(false).await.unwrap();
    assert!(!out.host_spoke);
    let bodies = e.fake.bodies();
    assert_eq!(bodies.len(), 4);
    assert_prefix_chain(&bodies);
    let json = e.fake.json();
    let tools = json[0]["tools"].to_string();
    assert!(tools.contains("find_people") && tools.contains("set_mode"));
    for v in &json {
        assert_eq!(head(v), head(&json[0]));
    }
    let digest = list(&json[0]).last().unwrap().to_string();
    assert!(digest.contains("Today is ann's birthday."), "{digest}");
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["host", "host", "host", "host"]);
}

#[tokio::test]
async fn the_meta_layer_never_leaves_the_hosts_own_log() {
    let e = env(WireApi::Responses);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent
        .with_world(|w| channel::add_participant(w, g, &Actor::Host).unwrap());
    let ch = direct(&e, "ann");
    e.fake
        .push([say("host hi"), say("group hi"), say("ann hi")]);
    e.agent.send(host, "hello", None).await.unwrap();
    e.agent.send(g, "jasmine tea", None).await.unwrap();
    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    let bodies: Vec<String> = e.fake.bodies().iter().map(|b| body_text(b)).collect();
    assert!(bodies[0].contains(META) && bodies[0].contains(IN_WORLD));
    assert!(!bodies[1].contains(META), "group log carries no meta layer");
    assert!(
        bodies[1].contains(IN_WORLD),
        "the host appears in-world in a group"
    );
    assert!(!bodies[2].contains(META) && !bodies[2].contains(IN_WORLD));
    for c in [g, ch] {
        assert!(!log_bytes(&e.agent, c).contains(META));
    }
    // The host's tools stay in its own log too.
    assert!(!bodies[1].contains("find_people"));
}

#[tokio::test]
async fn a_shared_log_carries_only_what_everyone_there_may_recall() {
    let e = env(WireApi::Responses);
    let direct_ann = direct(&e, "ann");
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent.with_world(|w| {
        let write = |aud: Audience, text: &str| {
            fact::write(w, &NewFact::new(Actor::User, aud, FactKind::Fact, text), T0).unwrap()
        };
        write(Audience::Own(p("ann")), "ann secret jasmine recipe");
        write(
            Audience::Participants(direct_ann),
            "private jasmine promise",
        );
        write(Audience::Participants(g), "group jasmine plan");
        write(Audience::World, "world jasmine conclusion");
    });
    e.fake.push([say("g"), say("d")]);
    e.agent.send(g, "jasmine tea", None).await.unwrap();
    e.agent.send(direct_ann, "jasmine tea", None).await.unwrap();
    let group_log = log_bytes(&e.agent, g);
    assert!(group_log.contains("group jasmine plan") && group_log.contains("world jasmine"));
    assert!(!group_log.contains("secret") && !group_log.contains("private jasmine"));
    let direct_log = log_bytes(&e.agent, direct_ann);
    assert!(direct_log.contains("secret") && direct_log.contains("private jasmine"));
}

#[tokio::test]
async fn the_placeholder_becomes_the_users_name_and_a_rename_rolls_every_log() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    let bo = direct(&e, "bo");
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([say("a"), say("b"), say("h")]);
    e.agent.send(ann, "jasmine tea", None).await.unwrap();
    e.agent.send(bo, "forge", None).await.unwrap();
    e.agent.send(host, "hi", None).await.unwrap();
    for b in e.fake.bodies() {
        let t = body_text(&b);
        assert!(!t.contains("<U>"), "a placeholder reached the model: {t}");
    }
    let first = body_text(&e.fake.bodies()[0]);
    assert!(
        first.contains("Dr.Doc"),
        "no name yet: the corpus's word for you"
    );
    assert!(
        first.contains("Dr.Doc poured the jasmine tea"),
        "retrieved text too"
    );
    let before = [ann, bo, host].map(|c| segments(&e.agent, c));

    e.agent
        .with_world(|w| assert!(settings::set_user_name(w, Some("Rhea")).unwrap()));
    e.fake.push([
        call("wrapup", json!({"facts": [], "summary": "tea"})),
        call("wrapup", json!({"facts": [], "summary": "forge"})),
    ]);
    e.agent.on_rename().await.unwrap();
    for (c, old) in [ann, bo, host].iter().zip(&before) {
        let segs = segments(&e.agent, *c);
        assert_eq!(segs.len(), 2, "channel {c} rolled");
        // Sent bytes are never rewritten.
        assert_eq!(segs[0], old[0]);
        let shape = agent::request::Shape::parse(&segs[1].shape).unwrap();
        assert_eq!(shape.user, "Rhea");
        assert!(!body_text(&segs[1].prefix_b).contains("Dr.Doc"));
    }
    assert!(body_text(&segments(&e.agent, ann)[1].prefix_b).contains("Dr.Rhea"));
    e.fake.push([say("Hello, Dr.Rhea.")]);
    e.agent.send(ann, "jasmine tea", None).await.unwrap();
    let last = body_text(e.fake.bodies().last().unwrap());
    assert!(last.contains("Dr.Rhea poured the jasmine tea") && !last.contains("Dr.Doc"));
}

#[tokio::test]
async fn a_rename_without_the_hook_still_rolls_on_the_next_turn() {
    let e = env(WireApi::Chat);
    let ann = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent.send(ann, "hi", None).await.unwrap();
    e.agent
        .with_world(|w| settings::set_user_name(w, Some("Rhea")).unwrap());
    e.fake
        .push([call("wrapup", json!({"facts": []})), say("b")]);
    e.agent.send(ann, "hi again", None).await.unwrap();
    assert_eq!(segments(&e.agent, ann).len(), 2);
}

#[tokio::test]
async fn an_evicted_log_is_rebuilt_from_what_the_save_keeps() {
    let e = env(WireApi::Chat);
    let ann = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent.send(ann, "first words", None).await.unwrap();
    e.agent
        .with_world(|w| settings::set_user_name(w, Some("Rhea")).unwrap());
    e.fake.push([
        call(
            "wrapup",
            json!({"facts": [], "summary": "talked about tea"}),
        ),
        say("b"),
    ]);
    e.agent.send(ann, "second words", None).await.unwrap();
    assert_eq!(segments(&e.agent, ann).len(), 2);
    e.agent.with_world(|w| world::log::clear(w).unwrap());
    let before = e.fake.bodies().len();
    e.fake.push([say("c")]);
    e.agent.send(ann, "third words", None).await.unwrap();

    // One request: no wrap-up ran on the old log, which is gone.
    assert_eq!(e.fake.bodies().len(), before + 1);
    let segs = segments(&e.agent, ann);
    assert_eq!(segs.len(), 1);
    // The new opening block has the stored summary and the last messages.
    let c = body_text(&segs[0].prefix_c);
    assert!(c.contains("talked about tea"), "{c}");
    assert!(
        c.contains("second words") && c.contains("first words"),
        "{c}"
    );
    // Every message is still there for the user.
    let texts: Vec<String> = e.agent.with_world(|w| {
        world::message::history(w, ann, None, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect()
    });
    assert_eq!(texts.iter().filter(|t| t.ends_with("words")).count(), 3);
}

#[tokio::test]
async fn the_bio_reaches_every_log_when_set_and_nothing_is_said_when_empty() {
    let e = env(WireApi::Chat);
    let ann = direct(&e, "ann");
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([say("a"), say("h")]);
    e.agent.send(ann, "hi", None).await.unwrap();
    e.agent.send(host, "hi", None).await.unwrap();
    for b in e.fake.bodies() {
        assert!(
            !body_text(&b).contains("about themselves"),
            "no bio, no line"
        );
    }
    assert_eq!(
        segments(&e.agent, ann)[0]
            .shape
            .matches("\"about\":\"\"")
            .count(),
        1
    );

    e.agent.with_world(|w| {
        assert!(settings::set_user_bio(w, Some("Keeps bees on the roof.")).unwrap())
    });
    e.fake.push([
        call("wrapup", json!({"facts": [], "summary": "hi"})),
        call("wrapup", json!({"facts": [], "summary": "hi"})),
    ]);
    e.agent.on_rename().await.unwrap();
    for c in [ann, host] {
        let segs = segments(&e.agent, c);
        assert_eq!(segs.len(), 2, "channel {c} rolled for the new bio");
        // The segment before it keeps its bytes; the new one carries the user's words as typed.
        assert!(!body_text(&segs[0].prefix_a).contains("bees"));
        let a = body_text(&segs[1].prefix_a);
        assert!(
            a.contains("says this about themselves: Keeps bees on the roof."),
            "{a}"
        );
    }
    // Setting the same bio again rolls nothing.
    e.agent.with_world(|w| {
        assert!(!settings::set_user_bio(w, Some("Keeps bees on the roof.")).unwrap())
    });
    e.agent.on_rename().await.unwrap();
    assert_eq!(segments(&e.agent, ann).len(), 2);

    // Clearing it rolls again and the line is gone.
    e.agent
        .with_world(|w| assert!(settings::set_user_bio(w, None).unwrap()));
    e.fake.push([
        call("wrapup", json!({"facts": [], "summary": "hi"})),
        call("wrapup", json!({"facts": [], "summary": "hi"})),
    ]);
    e.agent.on_rename().await.unwrap();
    let segs = segments(&e.agent, ann);
    assert_eq!(segs.len(), 3);
    assert!(!body_text(&segs[2].prefix_a).contains("about themselves"));
}

#[tokio::test]
async fn usage_is_metered_per_shape_with_cache_hits_and_quota() {
    let e = env_with(endpoints(WireApi::Responses, true, None), |c| {
        c.world.quota.window_1h.middle = 1_000_000.0;
    });
    let ch = direct(&e, "ann");
    e.fake.push([say("one"), say("two")]);
    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    e.agent.send(ch, "more", None).await.unwrap();
    let m = meter(&e.agent);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].2, 0, "first call: nothing cached");
    assert!(
        m[1].2 > 0,
        "second call reads the first one's prefix from cache"
    );
    let now = T0;
    let report = e.agent.with_world(|w| {
        let status =
            world::quota::status(w, world::Tier::Middle, now, &Default::default()).unwrap();
        agent::meter::report(w, now, world::quota::WINDOW_MS, Some(&status)).unwrap()
    });
    let get = |k: &str| report.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
    assert!(get("inject.direct").unwrap() > 0.0);
    let hit = get("inject.cache_hit").unwrap();
    assert!(hit > 0.0 && hit < 1.0);
    assert!(get("quota.window_use").is_some());
    // Points follow the register's price ratios: uncached + c * cached + o * output.
    let points: Vec<f64> = e.agent.with_world(|w| {
        let mut s = w.prepare("SELECT points FROM meter ORDER BY id").unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    });
    let expect = m[1].1 as f64 + 0.25 * m[1].2 as f64 + 4.0 * m[1].3 as f64;
    assert!((points[1] - expect).abs() < 1e-9);
    let totals = e
        .agent
        .with_world(|w| world::quota::totals_by_shape(w, 0, now).unwrap());
    assert_eq!(totals[0].0, Shape::Direct);
    assert_eq!(totals[0].1.calls, 2);
}

#[tokio::test]
async fn cache_writes_on_the_messages_protocol_cost_a_third_term() {
    // The fake reports 3 fresh input tokens and the rest of what the prefix has not read
    // as written to the cache. `cost.w` prices a write when the model has no price.
    for (w, priced) in [(1.25, false), (2.0, true)] {
        let mut ep = endpoints(WireApi::Messages, true, None);
        if priced {
            let m = &mut ep.profiles[0].models[0];
            (
                m.price_in,
                m.price_in_cached,
                m.price_in_cache_write,
                m.price_out,
            ) = (Some(2.0), Some(0.5), Some(4.0), Some(8.0));
        }
        let e = env_with(ep, |_| {});
        let ch = direct(&e, "ann");
        e.fake.push([say("one"), say("two")]);
        e.agent.send(ch, "jasmine tea", None).await.unwrap();
        e.agent.send(ch, "more", None).await.unwrap();
        let m = meter(&e.agent);
        let points: Vec<f64> = e.agent.with_world(|w| {
            let mut s = w.prepare("SELECT points FROM meter ORDER BY id").unwrap();
            s.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        });
        let (uncached, cached, output) = (m[1].1 as f64, m[1].2 as f64, m[1].3 as f64);
        let written = uncached - 3.0;
        assert!(written > 0.0 && cached > 0.0, "{m:?}");
        // Ratios: c and o from the prices when there are any (0.25, 4 either way).
        let expect = 3.0 + w * written + 0.25 * cached + 4.0 * output;
        assert!(
            (points[1] - expect).abs() < 1e-9,
            "{} vs {expect}",
            points[1]
        );
    }
}

#[tokio::test]
async fn an_exhausted_window_stops_calls_with_the_hosts_fixed_line() {
    let e = env_with(endpoints(WireApi::Responses, true, None), |c| {
        c.world.quota.window_1h.middle = 10.0;
        c.world.quota.call_points = 1.0;
    });
    let ch = direct(&e, "ann");
    e.fake.push([say("one")]);
    e.agent.send(ch, "hi", None).await.unwrap();
    let err = e.agent.send(ch, "again", None).await.unwrap_err();
    assert!(matches!(
        err,
        agent::Error::QuotaExhausted {
            release_at: Some(_)
        }
    ));
    assert_eq!(e.fake.bodies().len(), 1, "no call was made");
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let line = e.agent.history(host, None, 5).unwrap().pop().unwrap();
    assert!(
        line.text
            .starts_with("The quota for this period is used up")
    );
    // The user's message is kept.
    assert!(
        e.agent
            .history(ch, None, 5)
            .unwrap()
            .iter()
            .any(|m| m.text == "again")
    );
}

#[tokio::test]
async fn nobody_without_a_persona_is_ever_given_a_session() {
    let e = env(WireApi::Responses);
    assert!(e.agent.has_persona("ann") && !e.agent.has_persona("cy"));
    assert!(matches!(
        e.agent.open_direct(&p("cy")),
        Err(agent::Error::NoPersona(_))
    ));
    assert!(matches!(
        e.agent.create_group(&[p("ann"), p("cy")], None),
        Err(agent::Error::NoPersona(_))
    ));
    let enable = api::types::Target::Person { id: "cy".into() };
    assert!(
        e.agent
            .set_mode(&enable, api::types::Mode::Enabled)
            .is_err()
    );
    // A group that already holds him (made elsewhere): he is never addressed.
    let g = e.agent.with_world(|w| {
        channel::create_group(w, &[p("ann"), p("cy")], None, Origin::User).unwrap()
    });
    e.fake.push([say("ann answers")]);
    e.agent
        .send(g, "cy, the tower over the river?", None)
        .await
        .unwrap();
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(entry.contains("ann answers."), "{entry}");
    assert!(!body_text(&segments(&e.agent, g)[0].prefix_b).contains("You are cy."));
    // Not a colleague to pull in, not someone the host can find.
    let ch = direct(&e, "ann");
    e.fake
        .push([call("request_join", json!({"person": "cy"})), say("no one")]);
    e.agent.send(ch, "get cy", None).await.unwrap();
    assert!(log_bytes(&e.agent, ch).contains("Nobody suitable is available."));
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("find_people", json!({"topic": "tower river"})),
        say("nobody"),
    ]);
    e.agent
        .send(host, "who knows the tower?", None)
        .await
        .unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(!log.contains("(cy)"), "find_people never offers him");
}

#[tokio::test]
async fn presence_opens_with_a_seed_as_a_harness_turn() {
    let e = env(WireApi::Responses);
    e.agent.with_world(|w| {
        bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap();
        settings::set(w, settings::USER_BIRTHDAY, "03-10").unwrap();
    });
    // A birthday is news only for someone the user has talked to.
    let ann = direct(&e, "ann");
    e.agent.with_world(|w| {
        world::message::append(w, ann, &Actor::User, "hello", None, None, T0).unwrap();
    });
    // The first open is the welcome alone.
    let first = e.agent.presence(true).await.unwrap();
    assert!(first.host_spoke && first.opened.is_none() && e.fake.bodies().is_empty());
    e.clock.advance(31 * 60_000);
    to_slot_of_part(&e, "23:00", "09:00");
    e.fake
        .push([say("Ann's birthday."), say("Happy birthday, Dr.Doc.")]);
    let out = e.agent.presence(true).await.unwrap();
    assert!(out.host_spoke);
    let (who, ch) = out.opened.unwrap();
    assert_eq!(who, p("ann"));
    let entry = list(&e.fake.json()[1]).last().unwrap().to_string();
    assert!(entry.contains("ann speaks first.") && entry.contains("Doc's birthday"));
    let msgs = e.agent.history(ch, None, 5).unwrap();
    assert_eq!(msgs.last().unwrap().text, "Happy birthday, Dr.Doc.");
    assert!(
        e.sink
            .take()
            .iter()
            .any(|ev| matches!(ev, agent::Event::Notification(_)))
    );
    assert_eq!(meter(&e.agent).last().unwrap().0, "opening");
    // Used once: the next presence has no seed. His opening session idled out while
    // the user was away, so it is wrapped up; his coming by is no news for the host.
    e.clock.advance(31 * 60_000);
    e.fake.push([call("wrapup", json!({"facts": []}))]);
    let again = e.agent.presence(false).await.unwrap();
    assert!(again.opened.is_none() && !again.host_spoke);
    assert!(!again.digest.is_empty(), "the panel still lists him");
    assert_eq!(e.fake.left(), 0);
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["host", "opening", "wrapup"]);
}

#[tokio::test]
async fn a_persons_visit_makes_no_host_message() {
    let e = env(WireApi::Responses);
    e.agent
        .with_world(|w| bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap());
    let host = e.agent.with_world(|w| world::channel::host(w).unwrap());
    // The welcome, then a day with nothing from the user: his first slot of the day.
    assert!(e.agent.presence(true).await.unwrap().host_spoke);
    let welcome = e.agent.history(host, None, 10).unwrap().len();
    let quiet = world::params::Seed::default().quiet_hours;
    let (start, _) = world::clock::waking_window(Some(&quiet));
    let day = world::clock::Now::utc(T0 + world::clock::DAY_MS).local_day_start();
    let slot = world::seed::Slots::new(Some(&quiet), world::clock::Now::utc(day), 5, 0).at(0);
    let target = day + (i64::from(start) + i64::from(slot) + 1) * 60_000;
    e.clock.advance(target - T0);
    e.fake.push([say("Doc, I was passing by.")]);
    let out = e.agent.presence(true).await.unwrap();
    let (who, _) = out.opened.expect("a visit");
    assert_eq!(who, p("ann"));
    assert!(!out.host_spoke);
    assert_eq!(e.fake.left(), 0);
    // The prompt has ann going to Doc, or the two meeting; Doc does not walk in on her.
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(
        entry.contains("ann speaks first. ann is the one who goes to Doc"),
        "{entry}"
    );
    assert!(
        entry.contains("Doc did not come looking for ann"),
        "{entry}"
    );
    assert!(entry.contains("You stop by where Doc is, or the two of you run into each other"));
    assert_eq!(e.agent.history(host, None, 10).unwrap().len(), welcome);
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["opening"], "no host turn at all");
    let panel = e.agent.world_digest(agent::Clock::now(&*e.clock)).unwrap();
    assert!(!panel.is_empty(), "the panel lists him");
}

#[tokio::test]
async fn the_host_announces_each_waiting_item_once_even_across_a_restart() {
    let dir = tempdir::Dir::new();
    let file = dir.0.join("world.db");
    let open = || {
        let e = env_on(
            world::World::open(&file).unwrap(),
            endpoints(WireApi::Responses, true, None),
            retrieve(),
            |_| {},
        );
        e.agent
            .with_world(|w| bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap());
        // A birthday is news only for someone the user has talked to.
        let ann = direct(&e, "ann");
        e.agent.with_world(|w| {
            world::message::append(w, ann, &Actor::User, "hello", None, None, T0).unwrap();
        });
        e
    };
    let e = open();
    // The first open is the pre-written welcome; the birthday is then news on the next return.
    assert!(e.agent.presence(true).await.unwrap().host_spoke);
    assert_eq!(e.fake.bodies().len(), 0);
    e.clock.advance(31 * 60_000);
    e.fake.push([say("It is ann's birthday.")]);
    assert!(e.agent.presence(false).await.unwrap().host_spoke);
    let calls = e.fake.bodies().len();

    // Back again and again with nothing new: the panel is full, the host is silent.
    for _ in 0..3 {
        e.clock.advance(31 * 60_000);
        let out = e.agent.presence(true).await.unwrap();
        assert!(!out.host_spoke && !out.digest.items.is_empty());
    }
    assert_eq!(e.fake.bodies().len(), calls);

    // A restart on the same world is no different, and the introduction does not repeat.
    drop(e);
    let e = open();
    let out = e.agent.presence(true).await.unwrap();
    assert!(!out.host_spoke && !out.digest.items.is_empty());
    assert_eq!(e.fake.bodies().len(), 0);

    // A person writing is no news for the host: the panel shows it, the host stays out.
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        world::message::append(w, ch, &Actor::Person(p("ann")), "hi", None, None, T0).unwrap();
    });
    e.clock.advance(31 * 60_000);
    assert!(!e.agent.presence(false).await.unwrap().host_spoke);
    assert_eq!(e.fake.bodies().len(), 0);

    // The next day the birthday is over and nothing else is new.
    e.clock.advance(24 * 3_600_000);
    let out = e.agent.presence(false).await.unwrap();
    assert!(!out.host_spoke);
    assert_eq!(e.fake.bodies().len(), 0);
}

#[test]
fn flows_are_send() {
    fn send<T: Send>(_: &T) {}
    let e = env(WireApi::Chat);
    let posted = agent::Posted {
        channel: ChannelId(1),
        message: world::MessageId(1),
        text: String::new(),
        image: None,
        authorized: false,
        reply_to: None,
    };
    send(&e.agent.respond(posted));
    send(&e.agent.presence(true));
    send(&e.agent.wrapup(ChannelId(1)));
    send(&e.agent.on_rename());
    send(&e.agent.on_event());
}

#[tokio::test]
async fn tick_wraps_up_idle_conversations_and_nothing_else() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([say("hi")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    assert_eq!(e.agent.tick(false).await.unwrap(), None);
    assert_eq!(e.fake.bodies().len(), 1, "not idle yet: no call");
    e.clock.advance(31 * 60_000);
    e.fake.push([call(
        "wrapup",
        json!({"facts": [{"kind": "fact", "text": "Said hello"}]}),
    )]);
    e.agent.tick(false).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 2);
    assert_prefix_chain(&e.fake.bodies());
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
        1
    );
    e.agent.tick(false).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 2, "wrapped up once");
}

#[tokio::test]
async fn a_colleague_never_reads_memories_he_was_not_there_for() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        let new = NewFact::new(
            Actor::User,
            Audience::Own(p("ann")),
            FactKind::Fact,
            "ann secret jasmine recipe",
        );
        fact::write(w, &new, T0).unwrap();
    });
    e.fake.push([
        say("EARLIER_ANSWER"),
        call("request_join", json!({"person": "bo"})),
        say("Bo: GUEST_ANSWER"),
        say("Ann: back to tea."),
    ]);
    e.agent
        .send(ch, "jasmine tea EARLIER_QUESTION", None)
        .await
        .unwrap();
    assert!(
        log_bytes(&e.agent, ch).contains("secret"),
        "alone with ann it is hers"
    );
    let question = "ask bo about the forge blade";
    e.agent.send(ch, question, None).await.unwrap();
    assert!(
        !e.agent
            .with_world(|w| channel::get(w, ch).unwrap().has(&Actor::Person(p("bo"))))
    );
    e.agent.send(ch, "and the tea?", None).await.unwrap();
    let segs = segments(&e.agent, ch);
    assert_eq!(segs.len(), 1, "a guest does not roll the owner's segment");
    let requests = e.fake.json();
    assert_eq!(requests.len(), 4);
    assert_guest_request(&requests[2], question);
    assert!(!requests[2].to_string().contains("secret"));
    let owner = requests[3].to_string();
    assert!(owner.contains("secret"));
    assert!(
        list(&requests[3])
            .iter()
            .any(|m| m["role"] == "assistant" && m["content"] == "GUEST_ANSWER")
    );
    assert!(!owner.contains("You are bo."));
    let mut bodies = e.fake.bodies();
    bodies.remove(2);
    assert_prefix_chain(&bodies);
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["direct", "direct", "direct", "direct"]);
}

#[tokio::test]
async fn a_log_continues_across_a_change_of_wire_api() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([say("one"), say("two"), say("three")]);
    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    // The user points the chat role at another protocol: the log goes on, only the
    // next call misses the cache, and the call after it extends that one again.
    e.agent
        .set_endpoints(endpoints(WireApi::Chat, true, None))
        .unwrap();
    e.agent.send(ch, "more", None).await.unwrap();
    e.agent.send(ch, "and more", None).await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 1);
    let bodies = e.fake.bodies();
    let (first, second) = (e.fake.json()[0].clone(), e.fake.json()[1].clone());
    assert_ne!(
        head(&first),
        head(&second),
        "another protocol, another body"
    );
    assert!(
        !e.fake.json()[1].to_string().contains("enc-0"),
        "the old protocol's reasoning item is not sent to the new one"
    );
    assert_prefix_chain(&bodies[1..]);
    let v = &e.fake.json()[2];
    let all = list(v).iter().map(Value::to_string).collect::<String>();
    assert!(
        all.contains("one") && all.contains("two"),
        "the whole log is sent"
    );
}

fn write_plan(e: &Env, ch: ChannelId, text: &str, due: i64) -> world::FactId {
    e.agent.with_world(|w| {
        let new = NewFact::plan(
            Actor::Person(p("ann")),
            Audience::Participants(ch),
            world::Owner::User,
            due,
            text,
        );
        fact::write(w, &new, T0 - 3_600_000).unwrap().id()
    })
}

fn outcome_of(e: &Env, id: world::FactId) -> Option<world::Outcome> {
    e.agent.with_world(|w| fact::get(w, id).unwrap().outcome)
}

#[tokio::test]
async fn the_wrapup_lists_the_open_plans_and_settles_each_from_the_report() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let sent = write_plan(&e, ch, "Send the supply form", T0 + 3_600_000);
    let visit = write_plan(&e, ch, "Visit the lab", T0 + 7_200_000);
    let call_home = write_plan(&e, ch, "Call home", T0 + 10_800_000);
    // A plan of someone else's talk is not listed, so it cannot be reported on.
    let other = direct(&e, "bo");
    let theirs = e.agent.with_world(|w| {
        let new = NewFact::plan(
            Actor::Person(p("bo")),
            Audience::Participants(other),
            world::Owner::Both,
            T0 + 3_600_000,
            "Bo's own plan",
        );
        fact::write(w, &new, T0).unwrap().id()
    });
    e.fake.push([
        say("I sent the form this morning, it is done."),
        call(
            "wrapup",
            json!({"facts": [],
                   "plans": [{"id": sent.0, "state": "done"},
                             {"id": visit.0, "state": "dropped"},
                             {"id": call_home.0, "state": "open"},
                             {"id": theirs.0, "state": "done"}]}),
        ),
    ]);
    let before = e
        .agent
        .with_world(|w| bond::user_bond(w, &p("ann")).unwrap().trust_exact);
    e.agent
        .send(
            ch,
            "Did you send the supply form? Forget the lab visit.",
            None,
        )
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();

    // The request names each open plan with its number, and not the other talk's.
    let ask = last_entry(&e);
    for id in [sent, visit, call_home] {
        assert!(ask.contains(&format!("[{}]", id.0)), "{ask}");
    }
    assert!(
        ask.contains("Send the supply form") && ask.contains("for Doc"),
        "{ask}"
    );
    assert!(!ask.contains("Bo's own plan"), "{ask}");
    assert!(
        !ask.contains("Memories already held"),
        "listed once, as plans: {ask}"
    );

    assert_eq!(outcome_of(&e, sent), Some(world::Outcome::Done));
    assert_eq!(outcome_of(&e, visit), Some(world::Outcome::Dropped));
    assert_eq!(
        outcome_of(&e, call_home),
        None,
        "still open, left as it was"
    );
    assert_eq!(
        outcome_of(&e, theirs),
        None,
        "another talk's plan is out of reach"
    );
    let after = e
        .agent
        .with_world(|w| bond::user_bond(w, &p("ann")).unwrap().trust_exact);
    assert!(after > before, "a finished plan is a step of trust");
    // The ones that ended are not listed again; the open one is.
    e.fake.push([say("Soon."), say("{}")]);
    e.agent.send(ch, "And the call?", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let ask = last_entry(&e);
    assert!(
        ask.contains(&format!("[{}] Call home", call_home.0)),
        "{ask}"
    );
    assert!(!ask.contains(&format!("[{}]", sent.0)), "{ask}");
}

#[tokio::test]
async fn a_plan_the_talk_finished_is_never_raised_again_and_an_open_one_is_raised_once() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let due = T0 - 60_000;
    let finished = write_plan(&e, ch, "Send the supply form", due);
    // It was done before it came due in the harness's eyes: marked by the user.
    e.agent.with_world(|w| {
        fact::mark(w, finished, world::Outcome::Done, &Default::default()).unwrap();
    });
    assert_eq!(
        e.agent.on_event().await.unwrap(),
        None,
        "a done plan is no seed"
    );
    assert!(e.fake.bodies().is_empty());

    // A waiting one opens, asking the person to settle it, and is open until the talk ends it.
    let waiting = write_plan(&e, ch, "Tea together at noon", due);
    e.fake.push([say("It is noon. Did the tea happen?")]);
    assert_eq!(e.agent.on_event().await.unwrap(), Some((p("ann"), ch)));
    let entry = last_entry(&e);
    assert!(
        entry.contains("A plan has come due: Tea together at noon") && entry.contains("Settle it"),
        "{entry}"
    );
    assert_eq!(outcome_of(&e, waiting), Some(world::Outcome::Raised));
    assert_eq!(e.agent.on_event().await.unwrap(), None, "raised once");
    e.fake.push([
        say("Then it is settled."),
        call(
            "wrapup",
            json!({"facts": [], "plans": [{"id": waiting.0, "state": "done"}]}),
        ),
    ]);
    e.agent
        .send(ch, "We had it an hour ago.", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    assert_eq!(outcome_of(&e, waiting), Some(world::Outcome::Done));
    assert_eq!(e.agent.on_event().await.unwrap(), None);
}

#[tokio::test]
async fn a_wrapup_writes_facts_plans_and_events_and_only_a_fact_about_the_user_is_a_seed() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Fine."),
        call(
            "wrapup",
            json!({"facts": [
                {"kind": "event", "text": "Handed in the approval form together"},
                {"kind": "plan", "text": "Tea tomorrow", "due": "2026-03-11T09:00", "owner": "person"}]}),
        ),
    ]);
    e.agent.send(ch, "We handed it in.", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let event = facts.iter().find(|f| f.kind == FactKind::Event).unwrap();
    assert_eq!(
        (event.due, event.owner, event.subject.clone()),
        (None, None, None)
    );
    let plan = facts.iter().find(|f| f.kind == FactKind::Plan).unwrap();
    assert_eq!(plan.owner, Some(world::Owner::Person));
    // Nothing about the user was written as a fact, so no memory seed is left to raise.
    e.agent.with_world(|w| {
        bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap();
        assert!(
            fact::visible_to_person(w, &p("ann"))
                .unwrap()
                .iter()
                .all(|f| f.kind != FactKind::Fact)
        );
    });
}

#[tokio::test]
async fn a_due_plan_opens_on_its_own_log_even_for_a_frozen_person() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        let new = NewFact::plan(
            Actor::Person(p("ann")),
            Audience::Participants(ch),
            world::Owner::Both,
            T0 - 60_000,
            "Tea together at noon",
        );
        fact::write(w, &new, T0 - 3_600_000).unwrap();
    });
    e.fake.push([say("It is noon, Dr.Doc. Tea?")]);
    let opened = e.agent.on_event().await.unwrap();
    assert_eq!(opened, Some((p("ann"), ch)));
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(
        entry.contains("A plan has come due: Tea together at noon"),
        "{entry}"
    );
    assert_eq!(meter(&e.agent)[0].0, "opening");
    let due = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert!(due[0].delivered, "brought up once");
    assert_eq!(due[0].outcome, Some(world::Outcome::Raised));
    assert_eq!(e.agent.on_event().await.unwrap(), None);
}

/// How many citation marks an entry holds, not counting the id tag of the user's message.
fn cited(entry: &str) -> usize {
    entry.matches("[#").count() - entry.matches("[#msg").count()
}

fn raw_id(m: &api::views::Message) -> world::MessageId {
    world::MessageId(m.id.0.parse().unwrap())
}

#[tokio::test]
async fn a_plan_nobody_could_bring_up_lapses_and_is_not_brought_up_late() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.agent.with_world(|w| {
        let new = NewFact::plan(
            Actor::Person(p("ann")),
            Audience::Participants(ch),
            world::Owner::Both,
            T0 - 60_000,
            "Tea together at noon",
        );
        fact::write(w, &new, T0 - 3_600_000).unwrap();
    });
    // She is switched off the whole time.
    let ann = api::types::Target::Person {
        id: api::types::PersonId::from("ann"),
    };
    e.agent.set_mode(&ann, api::types::Mode::Disabled).unwrap();
    e.clock.advance(80 * 3_600_000);
    e.agent.set_mode(&ann, api::types::Mode::Enabled).unwrap();
    assert_eq!(e.agent.on_event().await.unwrap(), None);
    assert!(e.fake.bodies().is_empty());
    let all = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert_eq!(all[0].outcome, Some(world::Outcome::Lapsed));
    assert!(all[0].delivered);
    // The host's reminder past its grace lapses too, and is not acted on (the daily opening
    // that tick may make is the only call, and it is not the host's).
    host_commitment(&e, "water the plants", T0 - 119 * 3_600_000);
    e.fake.push([say("Hello.")]);
    e.agent.tick(true).await.unwrap();
    let all = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert_eq!(all[1].outcome, Some(world::Outcome::Lapsed));
    assert!(host_texts(&e).is_empty(), "{:?}", host_texts(&e));
}

#[tokio::test]
async fn a_person_acts_on_a_due_promise_by_posting_into_a_group() {
    let (e, ch) = emulated_env();
    let group = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("plan the tea"))
        .unwrap();
    e.agent.with_world(|w| {
        let new = NewFact::plan(
            Actor::Person(p("ann")),
            Audience::Participants(ch),
            world::Owner::Both,
            T0 - 60_000,
            "Ask the tea group how far along it is",
        );
        fact::write(w, &new, T0 - 3_600_000).unwrap();
    });
    e.fake.push([
        say("I said I would ask.\n\u{21d2} say: plan the tea | How far along are you?"),
        say("Nearly done."),
    ]);
    assert_eq!(e.agent.on_event().await.unwrap(), Some((p("ann"), ch)));
    assert_eq!(
        e.agent.history(ch, None, 5).unwrap().last().unwrap().text,
        "I said I would ask."
    );
    let texts: Vec<_> = e
        .agent
        .history(group, None, 5)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(texts, ["How far along are you?", "Nearly done."]);
    let all = e.agent.with_world(|w| fact::all(w, false).unwrap());
    assert_eq!(all[0].outcome, Some(world::Outcome::Raised));
}

#[tokio::test]
async fn a_forward_reaches_the_recipient_with_its_author_and_is_answered() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([say("Cooler water, then.")]);
    e.agent
        .send(ann, "how should I brew tea?", None)
        .await
        .unwrap();
    let said = e.agent.history(ann, None, 5).unwrap().pop().unwrap();

    let (ch, posted) = e
        .agent
        .forward(raw_id(&said), &agent::Forward::Person(p("bo")))
        .unwrap();
    e.fake.push([say("Noted.")]);
    e.agent.respond(posted.unwrap()).await.unwrap();

    let msgs = e.agent.history(ch, None, 5).unwrap();
    assert_eq!(msgs[0].text, "Cooler water, then.");
    assert_eq!(
        msgs[0].forwarded_from,
        Some(api::types::Author::Person {
            id: api::types::PersonId("ann".into())
        })
    );
    assert_eq!(msgs[1].text, "Noted.");
    // The model reads who said it, not just the words.
    let entry = list(&e.fake.json()[1]).last().unwrap().to_string();
    assert!(
        entry.contains("forwards you this message") && entry.contains("Cooler water, then."),
        "{entry}"
    );
    // A follow-up to the forward must still name its original author.
    e.fake.push([say("That was Ann.")]);
    let reply = e
        .agent
        .post_reply(ch, "Who suggested this?", None, Some(raw_id(&msgs[0])))
        .unwrap();
    e.agent.respond(reply).await.unwrap();
    let quote = last_entry(&e);
    assert!(
        quote.contains("forwards you this message")
            && quote.contains("ann")
            && quote.contains("Cooler water"),
        "{quote}"
    );
    assert!(matches!(
        e.agent
            .forward(raw_id(&said), &agent::Forward::Person(p("cy"))),
        Err(agent::Error::NoPersona(_))
    ));
}

#[tokio::test]
async fn a_forward_to_the_host_cannot_act_for_the_user() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([say("Cooler water, then.")]);
    e.agent.send(ann, "tea?", None).await.unwrap();
    let said = e.agent.history(ann, None, 5).unwrap().pop().unwrap();
    let (host, posted) = e
        .agent
        .forward(raw_id(&said), &agent::Forward::Host)
        .unwrap();
    assert_eq!(host, e.agent.with_world(|w| channel::host(w).unwrap()));
    assert!(!posted.unwrap().authorized);
}

#[tokio::test]
async fn favorites_keep_a_message_as_its_author_wrote_it_and_nobody_answers() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([say("Cooler water, then.")]);
    e.agent
        .send(ann, "how should I brew tea?", None)
        .await
        .unwrap();
    let said = e.agent.history(ann, None, 5).unwrap().pop().unwrap();
    let calls = e.fake.bodies().len();

    let (fav, posted) = e
        .agent
        .forward(raw_id(&said), &agent::Forward::Favorites)
        .unwrap();
    assert!(posted.is_none());
    // The user's own notes join it, and no model is asked.
    e.agent.send(fav, "remember this", None).await.unwrap();
    let kept = e.agent.history(fav, None, 5).unwrap();
    assert_eq!(kept[0].text, "Cooler water, then.");
    assert_eq!(
        kept[0].author,
        api::types::Author::Person {
            id: api::types::PersonId("ann".into())
        }
    );
    assert_eq!(
        kept[0].original_at,
        Some(said.at),
        "the original time stays"
    );
    assert!(kept[0].forwarded_from.is_none());
    assert_eq!(kept[1].author, api::types::Author::User);
    assert_eq!(e.fake.bodies().len(), calls);
    // Saving the same message again, from the favorites, keeps its first author.
    let (_, again) = e
        .agent
        .forward(raw_id(&kept[0]), &agent::Forward::Favorites)
        .unwrap();
    assert!(again.is_none());
    assert_eq!(e.agent.history(fav, None, 5).unwrap().len(), 3);
    // The favorites are no one's conversation: nobody's unread count moves, and saved words
    // do not count as the user having written to anyone.
    assert_eq!(e.fake.bodies().len(), calls);
}

#[tokio::test]
async fn a_reply_tells_the_model_what_it_answers_and_is_quoted() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([say("A1."), say("A2."), say("A3.")]);
    e.agent.send(ann, "first question", None).await.unwrap();
    e.agent.send(ann, "second question", None).await.unwrap();
    let first = e.agent.history(ann, None, 10).unwrap()[0].clone();
    let posted = e
        .agent
        .post_reply(ann, "about the first one", None, Some(raw_id(&first)))
        .unwrap();
    let tag = format!("[#msg{}]", posted.message.0);
    e.agent.respond(posted).await.unwrap();

    let entry = list(&e.fake.json()[2]).last().unwrap().to_string();
    assert!(
        entry.contains("replies to") && entry.contains("first question"),
        "{entry}"
    );
    // Every user entry carries the id a later reply can quote it by.
    assert!(entry.contains(&tag), "{entry}");
    let hist = e.agent.history(ann, None, 10).unwrap();
    let mine = hist
        .iter()
        .find(|m| m.text == "about the first one")
        .unwrap();
    let quote = mine.reply.as_ref().unwrap();
    assert_eq!(quote.id, first.id);
    assert_eq!(quote.text, "first question");
    // A quote must come from the same channel.
    let bo = direct(&e, "bo");
    assert!(
        e.agent
            .post_reply(bo, "x", None, Some(raw_id(&first)))
            .is_err()
    );
}

#[tokio::test]
async fn a_person_may_quote_an_earlier_message_of_the_user_by_a_closing_line() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([
        say("A1."),
        say("A2."),
        say("Back to the first.\n\u{21a9} #msg1"),
    ]);
    e.agent.send(ann, "first question", None).await.unwrap();
    e.agent.send(ann, "second question", None).await.unwrap();
    e.agent.send(ann, "third", None).await.unwrap();
    let hist = e.agent.history(ann, None, 10).unwrap();
    let last = hist.last().unwrap();
    assert_eq!(
        last.text, "Back to the first.",
        "the closing line leaves the text"
    );
    assert_eq!(last.reply.as_ref().unwrap().text, "first question");
}

#[tokio::test]
async fn quoting_the_message_right_before_is_ignored() {
    let e = env(WireApi::Responses);
    let ann = direct(&e, "ann");
    e.fake.push([say("A1.\n\u{21a9} #msg1")]);
    e.agent.send(ann, "first question", None).await.unwrap();
    let hist = e.agent.history(ann, None, 10).unwrap();
    assert_eq!(hist[1].text, "A1.");
    assert!(hist[1].reply.is_none());
}

fn models_sent(e: &Env) -> Vec<String> {
    e.fake
        .json()
        .iter()
        .map(|v| v["model"].as_str().unwrap().to_owned())
        .collect()
}

fn metered_models(agent: &agent::Agent) -> Vec<(String, String)> {
    agent.with_world(|w| {
        let mut stmt = w
            .prepare("SELECT shape, model FROM meter ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

#[tokio::test]
async fn the_host_role_serves_the_host_and_chat_serves_persons() {
    for wire in WIRES {
        let e = env_with(endpoints_with_host(wire), |_| {});
        let host = e.agent.with_world(|w| channel::host(w).unwrap());
        let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
        e.agent
            .with_world(|w| channel::add_participant(w, g, &Actor::Host).unwrap());
        let ch = direct(&e, "ann");
        e.fake
            .push([say("host hi"), say("group hi"), say("ann hi")]);
        e.agent.send(host, "hello", None).await.unwrap();
        e.agent.send(g, "jasmine tea", None).await.unwrap();
        e.agent.send(ch, "jasmine tea", None).await.unwrap();
        assert_eq!(models_sent(&e), ["model-h", "model-a", "model-a"]);
        let metered = metered_models(&e.agent);
        assert_eq!(
            metered.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(),
            ["model-h", "model-a", "model-a"],
            "{metered:?}"
        );
    }
}

#[tokio::test]
async fn without_a_host_role_the_host_uses_chat() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([say("host hi")]);
    e.agent.send(host, "hello", None).await.unwrap();
    assert_eq!(models_sent(&e), ["model-a"]);
}

#[tokio::test]
async fn host_tool_actions_carry_what_a_front_end_needs_to_offer_a_switch() {
    use agent::Event;
    use api::views::ToolAction;
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("create_group", json!({"members": ["ann", "bo"]})),
        call("find_people", json!({"topic": "forge blade"})),
        say("The group is ready; you can open it from here."),
    ]);
    e.agent.send(host, "make a group", None).await.unwrap();
    let actions: Vec<ToolAction> = e
        .sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            Event::ToolCalled(t) => Some(t.action),
            _ => None,
        })
        .collect();
    let groups = e.agent.with_world(|w| {
        w.query_row("SELECT id FROM channel WHERE kind = 'group'", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    });
    assert!(
        actions.iter().any(|a| matches!(a,
            ToolAction::CreateGroup { members, channel: Some(c), .. }
                if members.len() == 2 && c.0 == groups.to_string())),
        "{actions:?}"
    );
    assert!(
        actions.iter().any(|a| matches!(a,
            ToolAction::FindPeople { persons, .. } if !persons.is_empty())),
        "{actions:?}"
    );
    // The model is told the id, and a stored message round-trips without it too.
    assert!(log_bytes(&e.agent, host).contains(&format!("Group {groups} created.")));
    let old: ToolAction = serde_json::from_str(r#"{"tool":"create_group","members":[]}"#).unwrap();
    assert!(matches!(old, ToolAction::CreateGroup { channel: None, .. }));
}

#[tokio::test]
async fn list_channels_names_the_conversations_and_offers_each() {
    use agent::Event;
    use api::views::{ChannelKind, ToolAction};
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    // A direct channel never written to is not a conversation yet.
    let _unused = direct(&e, "bo");
    let ann = direct(&e, "ann");
    e.fake.push([say("Ann: hello.")]);
    e.agent.send(ann, "hi", None).await.unwrap();
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([say("Ann: here."), say("Bo: here.")]);
    e.agent.send(g, "everyone?", None).await.unwrap();
    e.sink.take();

    e.fake.push([
        call("list_channels", json!({})),
        say("Two are open; pick one from the choices."),
    ]);
    e.agent
        .send(host, "what can I go back to?", None)
        .await
        .unwrap();
    let listed = e
        .sink
        .take()
        .into_iter()
        .find_map(|ev| match ev {
            Event::ToolCalled(t) => match t.action {
                ToolAction::ListChannels { channels } => Some(channels),
                _ => None,
            },
            _ => None,
        })
        .expect("a list_channels action");
    // The host's own channel and the empty one are left out. The fake clock does not
    // advance, so the order between the two is not asserted here.
    assert_eq!(listed.len(), 2);
    let group = listed
        .iter()
        .find(|c| c.kind == ChannelKind::Group)
        .unwrap();
    let direct = listed
        .iter()
        .find(|c| c.kind == ChannelKind::Direct)
        .unwrap();
    assert_eq!(group.id.0, g.to_string());
    assert_eq!(direct.members.len(), 1);
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("group of") && log.contains("with "), "{log}");
    // The usage guide is the host's alone.
    assert!(log.contains("operates this place"));
    assert!(!log_bytes(&e.agent, ann).contains("operates this place"));
    assert!(!log_bytes(&e.agent, g).contains("operates this place"));
}

// ---- hand-offs: a reply may end with a line naming who speaks next ----

fn texts(e: &Env, ch: world::ChannelId) -> Vec<(api::types::Author, String)> {
    e.agent
        .history(ch, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| (m.author, m.text))
        .collect()
}

#[tokio::test]
async fn a_reply_can_hand_the_turn_to_another_member() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake
        .push([say("Ann: bo knows.\n\u{2192} bo"), say("steel.")]);
    e.agent
        .send(g, "ann, where is the steel?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 2);
    let second = list(&json[1]).last().unwrap().to_string();
    assert!(second.contains("bo answers too"), "{second}");
    // The group's log explains the line; the stored words never carry it.
    let segs = segments(&e.agent, g);
    assert!(body_text(&segs[0].prefix_a).contains("hand the turn on"));
    let said = texts(&e, g);
    assert!(
        said.iter().all(|(_, t)| !t.contains('\u{2192}')),
        "{said:?}"
    );
    assert!(said.iter().any(|(_, t)| t == "bo knows."));
    assert!(said.iter().any(|(_, t)| t == "steel."));
    let shapes: Vec<String> = meter(&e.agent).into_iter().map(|r| r.0).collect();
    assert_eq!(shapes, ["group", "interject"]);
}

#[tokio::test]
async fn a_chain_never_repeats_a_speaker() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake.push([
        say("Ann: over to bo.\n\u{2192} bo"),
        say("Bo: back to ann.\n\u{2192} ann, bo"),
        say("Ann: never asked."),
    ]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 2);
    assert_eq!(e.fake.left(), 1);
}

#[tokio::test]
async fn a_hand_off_chain_stops_at_the_cap() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.group.collective_max = 2;
    });
    let g = three(&e);
    e.fake.push([
        say("Ann: to bo.\n\u{2192} bo"),
        say("Bo: to dee.\n\u{2192} dee"),
        say("Dee: too late."),
    ]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 2);

    // Handed members queue behind the remaining first speakers, then the cap counts all.
    let e = classifying(3);
    let g = three(&e);
    e.fake.push([
        say(r#"{"addressed": ["ann", "bo"]}"#),
        say("Ann: to dee.\n\u{2192} dee"),
        say("Bo: second."),
        say("Dee: third."),
        say("unused"),
    ]);
    e.agent.send(g, "ann and bo, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 4, "address call plus three replies");
    let said: Vec<String> = texts(&e, g).into_iter().map(|(_, t)| t).collect();
    let pos = |s: &str| said.iter().position(|t| t.starts_with(s)).unwrap();
    assert!(
        pos("to dee") < pos("second") && pos("second") < pos("third"),
        "{said:?}"
    );
}

#[tokio::test]
async fn hand_offs_to_strangers_the_user_and_the_host_are_ignored() {
    let e = env(WireApi::Chat);
    // Cy has no persona and is not in the group; bo is not either.
    let g = e.agent.create_group(&[p("ann"), p("dee")], None).unwrap();
    e.fake.push([
        say("Ann: hm.\n\u{2192} bo, cy, Doc, Hostess, nobody"),
        say("unused"),
    ]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
    let said = texts(&e, g);
    assert!(
        said.iter().all(|(_, t)| !t.contains('\u{2192}')),
        "{said:?}"
    );
}

#[tokio::test]
async fn a_disabled_member_is_not_handed_the_turn() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.agent
        .with_world(|w| bond::set_mode(w, &p("bo"), Mode::Disabled).unwrap());
    e.fake.push([say("Ann: hm.\n\u{2192} bo"), say("unused")]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
}

#[tokio::test]
async fn a_hand_off_round_ends_with_the_quota_band() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.world.quota.quiet_at = 0.0;
    });
    let g = three(&e);
    e.fake.push([say("Ann: hm.\n\u{2192} bo"), say("unused")]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    assert_eq!(e.fake.bodies().len(), 1);
}

#[tokio::test]
async fn the_hand_off_line_is_never_streamed() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake
        .push([say("Ann: bo knows.\n\u{2192} bo"), say("steel.")]);
    e.agent
        .send(g, "ann, where is the steel?", None)
        .await
        .unwrap();
    let streamed: Vec<String> = e
        .sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            agent::Event::MessageDelta(d) => Some(d.delta),
            _ => None,
        })
        .collect();
    assert!(!streamed.is_empty());
    assert!(
        streamed.iter().all(|d| !d.contains('\u{2192}')),
        "{streamed:?}"
    );
    let all = streamed.concat();
    assert!(all.contains("bo knows.") && all.contains("steel."), "{all}");
}

#[tokio::test]
async fn an_ordinary_interjection_hands_the_turn_to_nobody() {
    let e = env(WireApi::Chat);
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("smithing"))
        .unwrap();
    e.agent.with_world(|w| {
        channel::set_mode(w, g, Mode::Enabled).unwrap();
        bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap();
        bond::set_mode(w, &p("bo"), Mode::Enabled).unwrap();
    });
    e.fake.push([
        say("Ann: by name."),
        say("Bo: a line.\n\u{2192} ann"),
        say("unused"),
    ]);
    e.agent
        .send(g, "ann, jasmine tea at the forge blade?", None)
        .await
        .unwrap();
    assert_eq!(e.fake.bodies().len(), 2);
    let said = texts(&e, g);
    assert!(said.iter().any(|(_, t)| t == "a line."), "{said:?}");
}

#[tokio::test]
async fn a_reply_that_opens_with_the_previous_message_keeps_only_its_own_words() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake.push([
        say("Ann: the steel is in the hold.\n\u{2192} bo"),
        say("the steel is in the hold.\n\nBo: and the hold is locked.\n[#u1]\n"),
    ]);
    e.agent
        .send(g, "ann, where is the steel?", None)
        .await
        .unwrap();
    let said = texts(&e, g);
    assert!(
        said.iter()
            .any(|(_, t)| t.starts_with("and the hold is locked.")),
        "{said:?}"
    );
    assert_eq!(
        said.iter()
            .filter(|(_, t)| t.contains("the steel is in the hold"))
            .count(),
        1,
        "{said:?}"
    );
}

#[tokio::test]
async fn a_hand_off_line_before_the_citation_line_still_hands_the_turn_on() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake
        .push([say("Ann: ask bo.\n\u{2192} bo\n[#u1]"), say("steel.")]);
    e.agent
        .send(g, "ann, where is the steel?", None)
        .await
        .unwrap();
    let said = texts(&e, g);
    assert!(said.iter().any(|(_, t)| t == "steel."), "{said:?}");
    assert!(
        said.iter().all(|(_, t)| !t.contains('\u{2192}')),
        "{said:?}"
    );
}

fn last_entry(e: &Env) -> String {
    list(e.fake.json().last().unwrap())
        .last()
        .unwrap()
        .to_string()
}

/// The user entries of the last request, as texts.
fn user_texts(e: &Env) -> Vec<String> {
    let last = e.fake.json().pop().unwrap();
    list(&last)
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn every_user_entry_carries_the_clock_and_a_long_silence() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("One."), say("Two."), say("Three.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    // 12:20 on a Tuesday: no gap worth a word.
    e.clock.advance(20 * 60_000);
    e.agent.send(ch, "what time is it?", None).await.unwrap();
    e.clock.advance(30 * 3_600_000);
    e.agent.send(ch, "i am back", None).await.unwrap();
    let texts = user_texts(&e);
    assert_eq!(texts.len(), 3);
    assert!(
        texts[0].ends_with("[2026-03-10 Tuesday 12:00, midday] (yesterday was 2026-03-09 Monday, the day before 2026-03-08 Sunday)"),
        "{}",
        texts[0]
    );
    assert!(
        texts[1].ends_with("[2026-03-10 Tuesday 12:20, midday] (yesterday was 2026-03-09 Monday, the day before 2026-03-08 Sunday)"),
        "{}",
        texts[1]
    );
    assert!(
        texts[2].ends_with("[2026-03-11 Wednesday 18:20, evening] (yesterday was 2026-03-10 Tuesday, the day before 2026-03-09 Monday) (Doc last spoke 30 hours ago)"),
        "{}",
        texts[2]
    );
    // Entries already in the log are never rewritten: the prefix chain holds.
    assert_prefix_chain(&e.fake.bodies());
}

#[tokio::test]
async fn a_late_hour_reads_as_night_and_days_are_counted_from_two() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("One."), say("Two.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.clock
        .advance(3 * 86_400_000 + 11 * 3_600_000 + 30 * 60_000);
    e.agent.send(ch, "still there?", None).await.unwrap();
    let last = user_texts(&e).pop().unwrap();
    assert!(
        last.ends_with("[2026-03-13 Friday 23:30, night] (yesterday was 2026-03-12 Thursday, the day before 2026-03-11 Wednesday) (Doc last spoke 3 days ago)"),
        "{last}"
    );
}

const CLOCK_NOON: &str = "[2026-03-10 Tuesday 12:00, midday] (yesterday was 2026-03-09 Monday, the day before 2026-03-08 Sunday)";

#[tokio::test]
async fn the_clock_line_is_in_group_and_interject_entries_and_never_in_the_prefix() {
    let e = env(WireApi::Chat);
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("smithing"))
        .unwrap();
    e.agent.with_world(|w| {
        channel::set_mode(w, g, Mode::Enabled).unwrap();
        bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap();
        bond::set_mode(w, &p("bo"), Mode::Enabled).unwrap();
    });
    e.fake.push([
        say("Ann: by name."),
        say("Bo: a line."),
        say("Ann: later."),
        say("Bo: later too."),
    ]);
    e.agent
        .send(g, "ann, jasmine tea at the forge blade?", None)
        .await
        .unwrap();
    let before = segments(&e.agent, g).remove(0);
    e.clock.advance(20 * 60_000);
    e.agent
        .send(g, "ann, jasmine tea at the forge blade again?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    assert_eq!(json.len(), 4);
    let last = |i: usize| list(&json[i]).last().unwrap()["content"].to_string();
    for i in [0, 1] {
        assert!(last(i).ends_with(&format!("{CLOCK_NOON}\"")), "{}", last(i));
    }
    assert!(last(1).contains("may add one line"), "{}", last(1));
    for i in [2, 3] {
        assert!(
            last(i).ends_with("[2026-03-10 Tuesday 12:20, midday] (yesterday was 2026-03-09 Monday, the day before 2026-03-08 Sunday)\""),
            "{}",
            last(i)
        );
    }
    // The same prefix bytes on every turn: the clock is only ever in entries.
    let after = segments(&e.agent, g).remove(0);
    assert_eq!(
        (&before.prefix_a, &before.prefix_b, &before.prefix_c),
        (&after.prefix_a, &after.prefix_b, &after.prefix_c)
    );
    for block in [&after.prefix_a, &after.prefix_b, &after.prefix_c] {
        assert!(!body_text(block).contains("Tuesday"));
    }
    assert_prefix_chain(&e.fake.bodies());
}

#[tokio::test]
async fn a_chorus_reply_carries_the_clock_line_too() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    e.fake
        .push([say("Ann: bo knows.\n\u{2192} bo"), say("steel.")]);
    e.agent
        .send(g, "ann, where is the steel?", None)
        .await
        .unwrap();
    let json = e.fake.json();
    let second = list(&json[1]).last().unwrap()["content"].to_string();
    assert!(second.contains("bo answers too"), "{second}");
    assert!(second.ends_with(&format!("{CLOCK_NOON}\"")), "{second}");
}

#[tokio::test]
async fn a_reply_may_open_with_a_short_quote_and_a_new_round_never_trims_against_an_old_one() {
    let e = env(WireApi::Chat);
    let g = three(&e);
    // The user's message is shorter than the guard's threshold: a quote of it stays.
    e.fake.push([
        say("Ann, hi to you. The steel is in the hold.\n\u{2192} bo"),
        say("Bo: and the hold is locked."),
        // Next round: the first speaker opens with the last reply of the round before.
        say("Bo: and the hold is locked. I agree."),
    ]);
    e.agent.send(g, "Ann, hi", None).await.unwrap();
    e.agent
        .send(g, "bo, any news on the hold?", None)
        .await
        .unwrap();
    let said: Vec<String> = texts(&e, g).into_iter().map(|(_, t)| t).collect();
    assert!(
        said.contains(&"Ann, hi to you. The steel is in the hold.".to_owned()),
        "{said:?}"
    );
    assert!(
        said.contains(&"and the hold is locked. I agree.".to_owned()),
        "{said:?}"
    );
}

/// Every tool action the sink saw, with who made it.
fn tool_actions(e: &Env) -> Vec<(api::types::Author, api::views::ToolAction)> {
    e.sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            agent::Event::ToolCalled(t) => Some((t.author, t.action)),
            _ => None,
        })
        .collect()
}

fn group_count(e: &Env) -> i64 {
    e.agent.with_world(|w| {
        w.query_row(
            "SELECT count(*) FROM channel WHERE kind = 'group'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    })
}

#[tokio::test]
async fn a_persons_suggestion_is_an_offer_and_changes_nothing() {
    use api::views::ToolAction;
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        call("ask_host", json!({"find": ["bo"]})),
        say("Bo knows more about that than I do."),
    ]);
    e.agent.send(ch, "who forges blades?", None).await.unwrap();
    let seen = tool_actions(&e);
    assert!(
        seen.iter()
            .any(|(who, a)| matches!(who, api::types::Author::Person { .. })
                && matches!(a, ToolAction::FindPeople { persons, .. }
                if persons.iter().any(|x| x.id.0 == "bo"))),
        "{seen:?}"
    );
    // The offer is stored with the person's message; nothing was opened or joined.
    let stored = e.agent.history(ch, None, 5).unwrap();
    assert!(stored.last().unwrap().actions.len() == 1);
    assert_eq!(group_count(&e), 0);
    let here = e.agent.with_world(|w| channel::get(w, ch).unwrap());
    assert!(!here.has(&Actor::Person(p("bo"))));
    assert!(log_bytes(&e.agent, ch).contains("nothing has happened yet"));

    // A group: the offer names the person too and no group exists until it is accepted.
    e.fake.push([
        call("ask_host", json!({"group": ["bo", "dee"]})),
        say("A group would help."),
    ]);
    e.agent
        .send(ch, "can we get everyone?", None)
        .await
        .unwrap();
    let seen = tool_actions(&e);
    let members = seen.iter().find_map(|(_, a)| match a {
        ToolAction::CreateGroup {
            members,
            channel: None,
            ..
        } => Some(members.iter().map(|m| m.id.0.clone()).collect::<Vec<_>>()),
        _ => None,
    });
    assert_eq!(members.unwrap(), ["ann", "bo", "dee"]);
    assert_eq!(group_count(&e), 0);
    // Accepting is the user's own create_group, which makes it and opens nothing else.
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo"), p("dee")], None)
        .unwrap();
    assert_eq!(group_count(&e), 1);
    assert!(
        e.agent
            .with_world(|w| channel::get(w, g).unwrap())
            .has(&Actor::Person(p("dee")))
    );
}

#[tokio::test]
async fn a_suggestion_is_limited_to_the_roster_the_quota_and_once_per_reply() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    // Once per reply; a stranger, a person without a persona and a disabled person are refused.
    e.agent
        .with_world(|w| bond::set_mode(w, &p("dee"), Mode::Disabled).unwrap());
    e.fake.push([
        call("ask_host", json!({"group": ["bo"]})),
        call("ask_host", json!({"find": ["bo"]})),
        call("ask_host", json!({"group": ["nobody"]})),
        say("Done."),
    ]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let log = log_bytes(&e.agent, ch);
    assert!(
        log.contains("One suggestion is enough for a reply."),
        "{log}"
    );
    assert_eq!(tool_actions(&e).len(), 1);

    e.fake.push([
        call("ask_host", json!({"group": ["cy"]})),
        call("ask_host", json!({"group": ["dee"]})),
        say("No."),
    ]);
    e.agent.send(ch, "again", None).await.unwrap();
    assert!(
        tool_actions(&e).is_empty(),
        "no persona and disabled are never offered"
    );
    let log = log_bytes(&e.agent, ch);
    assert!(log.contains("That colleague is not available."), "{log}");
    assert!(!log.contains("Nobody suitable is available."), "{log}");

    // Each refusal has its own reason, so the model can correct itself.
    e.fake.push([
        call("ask_host", json!({"group": ["bo", "x1", "x2", "x3"]})),
        say("1."),
    ]);
    e.agent.send(ch, "many", None).await.unwrap();
    let log = log_bytes(&e.agent, ch);
    assert!(
        !log.contains("people can be named here"),
        "no cap on the size of a suggested group: {log}"
    );
    assert!(log.contains("Nobody on the roster answers to x1."), "{log}");
    e.fake
        .push([call("ask_host", json!({"group": ["ann"]})), say("2.")]);
    e.agent.send(ch, "alone", None).await.unwrap();
    let log = log_bytes(&e.agent, ch);
    assert!(
        log.contains("Name colleagues other than yourself."),
        "{log}"
    );
    e.fake
        .push([call("ask_host", json!({"find": ["zzz"]})), say("3.")]);
    e.agent.send(ch, "stranger", None).await.unwrap();
    let log = log_bytes(&e.agent, ch);
    assert!(
        log.contains("Nobody on the roster answers to zzz."),
        "{log}"
    );
    assert!(tool_actions(&e).is_empty());

    // Neither or both of the arguments is no suggestion.
    e.fake.push([
        call("ask_host", json!({})),
        call("ask_host", json!({"find": ["bo"], "group": ["bo"]})),
        say("Hm."),
    ]);
    e.agent.send(ch, "third", None).await.unwrap();
    assert!(tool_actions(&e).is_empty());

    // The quiet band closes unprompted offers like unprompted speech; a suggestion in the
    // reply to the user's own message is not unprompted and gets through.
    let q = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.world.quota.quiet_at = 0.0;
    });
    let ch = direct(&q, "ann");
    q.fake
        .push([call("ask_host", json!({"group": ["bo"]})), say("Offered.")]);
    q.agent.send(ch, "hello", None).await.unwrap();
    assert_eq!(
        tool_actions(&q).len(),
        1,
        "the user's own turn is never quiet"
    );
}

// ---- emulated tools: a person proposes through a closing line of the reply ----

fn group_topic(e: &Env, g: ChannelId) -> Option<String> {
    e.agent.with_world(|w| channel::get(w, g).unwrap().topic)
}

#[tokio::test]
async fn a_proposal_carries_a_short_purpose_on_both_paths() {
    use api::views::ToolAction;
    let purpose_of = |actions: &[ToolAction]| {
        actions.iter().find_map(|a| match a {
            ToolAction::CreateGroup { purpose, .. } => Some(purpose.clone()),
            _ => None,
        })
    };
    // Native tools: cut to one short line.
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let long = format!("plan a party\nsecond line {}", "x".repeat(80));
    e.fake.push([
        call("ask_host", json!({"group": ["bo", "dee"], "purpose": long})),
        say("A group would help."),
    ]);
    e.agent.send(ch, "everyone?", None).await.unwrap();
    let (_, actions) = turn_events(&e);
    assert_eq!(purpose_of(&actions), Some(Some("plan a party".to_owned())));
    // Without one, the offer has none.
    e.fake.push([
        call("ask_host", json!({"group": ["bo", "dee"]})),
        say("A group would help."),
    ]);
    e.agent.send(ch, "everyone?", None).await.unwrap();
    let (_, actions) = turn_events(&e);
    assert_eq!(purpose_of(&actions), Some(None));

    // Emulated tools: after a bar, ASCII or full-width.
    let (e, ch) = emulated_env();
    for bar in ["|", "\u{ff5c}"] {
        e.fake.push([say(&format!(
            "A group would help.\n{GROUP} Bo, dee {bar} plan a party"
        ))]);
        e.agent.send(ch, "everyone?", None).await.unwrap();
        let (streamed, actions) = turn_events(&e);
        assert!(!streamed.contains('\u{21d2}') && !streamed.contains("plan a party"));
        assert_eq!(purpose_of(&actions), Some(Some("plan a party".to_owned())));
    }
    // A line without a purpose still works.
    e.fake
        .push([say(&format!("A group would help.\n{GROUP} Bo, dee"))]);
    e.agent.send(ch, "everyone?", None).await.unwrap();
    assert_eq!(purpose_of(&turn_events(&e).1), Some(None));
    // The model is told how to write it.
    let body = String::from_utf8(e.fake.bodies()[0].clone()).unwrap();
    assert!(
        body.contains("ask_host") && body.contains("purpose"),
        "{body}"
    );
}

#[tokio::test]
async fn a_group_made_for_a_purpose_says_why_and_tells_every_member() {
    let e = env(WireApi::Chat);
    // As the user accepts a person's proposal: the topic is the purpose, and the host's
    // first line names it and who suggested it. No model call is made.
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("plan a party"))
        .unwrap();
    e.agent
        .group_opening(g, Some(&p("ann")), "plan a party")
        .unwrap();
    assert_eq!(group_topic(&e, g).as_deref(), Some("plan a party"));
    assert!(e.fake.bodies().is_empty());
    let first = e.agent.history(g, None, 5).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].author, api::types::Author::Host);
    assert!(
        first[0].text.contains("suggested this group: plan a party")
            && first[0].text.contains("ann"),
        "{}",
        first[0].text
    );
    // Every member's prompt carries the purpose as the topic.
    e.fake.push([say("Bo: gladly.")]);
    e.agent.send(g, "bo, shall we start?", None).await.unwrap();
    let body = String::from_utf8(e.fake.bodies()[0].clone()).unwrap();
    assert!(body.contains("Topic: plan a party"), "{body}");

    // The host's own create_group takes the same argument (and the old name).
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call(
            "create_group",
            json!({"members": ["ann", "dee"], "purpose": "plan a party"}),
        ),
        say("Done."),
    ]);
    e.agent.send(host, "make a group", None).await.unwrap();
    let made = e.agent.with_world(|w| {
        channel::list(w)
            .unwrap()
            .into_iter()
            .find(|c| c.kind == world::ChannelKind::Group && c.id != g)
            .unwrap()
    });
    assert_eq!(made.topic.as_deref(), Some("plan a party"));
    let line = e.agent.history(made.id, None, 5).unwrap();
    assert!(
        line[0].author == api::types::Author::Host
            && line[0].text.contains("suggested this group: plan a party"),
        "{line:?}"
    );
}

#[tokio::test]
async fn a_found_person_is_told_why_when_the_user_takes_them() {
    let e = env(WireApi::Chat);
    let bo = direct(&e, "bo");
    e.agent
        .found_opening(bo, Some(&p("ann")), "forge blade steel")
        .await
        .unwrap();
    // No model call; the line is in the person's log and shown as a service line.
    assert!(e.fake.bodies().is_empty());
    let shown = e.agent.history(bo, None, 5).unwrap();
    assert_eq!(shown.len(), 1);
    assert!(shown[0].service, "{shown:?}");
    assert!(
        shown[0].text.contains("suggested you could help")
            && shown[0].text.contains("forge blade steel")
            && shown[0].text.contains("ann"),
        "{}",
        shown[0].text
    );
    assert!(log_bytes(&e.agent, bo).contains("forge blade steel"));
    // Taking the same person again does not repeat it.
    e.agent
        .found_opening(bo, Some(&p("ann")), "forge blade steel")
        .await
        .unwrap();
    assert_eq!(e.agent.history(bo, None, 5).unwrap().len(), 1);
    // The host's own find offers say it was the host.
    let cy = direct(&e, "dee");
    e.agent.found_opening(cy, None, "tea").await.unwrap();
    assert!(
        e.agent.history(cy, None, 5).unwrap()[0]
            .text
            .contains("Host")
    );
    // The person answers when the user writes, and the reason is in what the model sees.
    e.fake.push([say("Steel, then.")]);
    e.agent.send(bo, "tell me about steel", None).await.unwrap();
    let body = String::from_utf8(e.fake.bodies()[0].clone()).unwrap();
    assert!(body.contains("suggested you could help"), "{body}");
}

const FIND: &str = "\u{21d2} find:";
const GROUP: &str = "\u{21d2} group:";

/// The events of a turn: streamed text, and the tool actions shown.
fn turn_events(e: &Env) -> (String, Vec<api::views::ToolAction>) {
    let mut streamed = String::new();
    let mut actions = Vec::new();
    for ev in e.sink.take() {
        match ev {
            agent::Event::MessageDelta(d) => streamed.push_str(&d.delta),
            agent::Event::ToolCalled(t) => actions.push(t.action),
            _ => {}
        }
    }
    (streamed, actions)
}

#[tokio::test]
async fn an_emulated_person_proposes_with_a_closing_line() {
    use api::views::ToolAction;
    let (e, ch) = emulated_env();
    e.fake
        .push([say(&format!("Bo knows more than I do.\n{FIND} Bo"))]);
    e.agent.send(ch, "find someone for me", None).await.unwrap();
    let (streamed, actions) = turn_events(&e);
    // The line is neither streamed nor stored, and the offer waits under the message.
    assert!(
        !streamed.contains('\u{21d2}') && streamed.contains("Bo knows"),
        "{streamed}"
    );
    assert!(
        matches!(actions.as_slice(), [ToolAction::FindPeople { persons, .. }]
            if persons.iter().any(|x| x.id.0 == "bo")),
        "{actions:?}"
    );
    let stored = e.agent.history(ch, None, 5).unwrap();
    let last = stored.last().unwrap();
    assert_eq!(last.text, "Bo knows more than I do.");
    assert_eq!(last.actions.len(), 1);
    assert_eq!(group_count(&e), 0);
    // No tool list is sent; the protocol is explained instead.
    let body = String::from_utf8(e.fake.bodies()[0].clone()).unwrap();
    assert!(body.contains("ask_host") && body.contains("action"));
}

#[tokio::test]
async fn an_emulated_group_proposal_matches_the_tool_path_and_makes_nothing() {
    use api::views::ToolAction;
    let (e, ch) = emulated_env();
    e.fake
        .push([say(&format!("A group would help.\n{GROUP} Bo, dee"))]);
    e.agent
        .send(ch, "can we get everyone?", None)
        .await
        .unwrap();
    let (streamed, text_path) = turn_events(&e);
    assert!(!streamed.contains('\u{21d2}'), "{streamed}");
    assert_eq!(group_count(&e), 0);
    let [
        ToolAction::CreateGroup {
            members,
            channel: None,
            ..
        },
    ] = text_path.as_slice()
    else {
        panic!("{text_path:?}");
    };
    assert_eq!(
        members.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
        ["ann", "bo", "dee"]
    );
    // The same offer as the tool call makes, so accepting it takes the one-shot path.
    let n = env(WireApi::Chat);
    let nch = direct(&n, "ann");
    n.fake.push([
        call("ask_host", json!({"group": ["bo", "dee"]})),
        say("A group would help."),
    ]);
    n.agent
        .send(nch, "can we get everyone?", None)
        .await
        .unwrap();
    let (_, tool_path) = turn_events(&n);
    assert_eq!(text_path, tool_path);
    let stored = e.agent.history(ch, None, 5).unwrap();
    assert_eq!(stored.last().unwrap().actions, text_path);
}

#[tokio::test]
async fn an_emulated_proposal_keeps_the_same_limits_as_the_tool() {
    let (e, ch) = emulated_env();
    e.agent
        .with_world(|w| bond::set_mode(w, &p("dee"), Mode::Disabled).unwrap());
    // One per reply: the second line is refused.
    e.fake.push([say(&format!("Ok.\n{FIND} Bo\n{GROUP} Bo"))]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let (_, actions) = turn_events(&e);
    assert_eq!(actions.len(), 1, "{actions:?}");
    // A stranger, a person without a persona and a disabled person are never offered.
    for who in ["nobody", "cy", "dee"] {
        e.fake.push([say(&format!("No.\n{GROUP} {who}"))]);
        e.agent.send(ch, "again", None).await.unwrap();
        let (streamed, actions) = turn_events(&e);
        assert!(actions.is_empty(), "{who}: {actions:?}");
        assert!(!streamed.contains('\u{21d2}'));
    }
    let stored = e.agent.history(ch, None, 9).unwrap();
    assert!(stored.last().unwrap().text == "No.");
    // The quiet band does not close the offer in the reply to the user's own message.
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let q = env_with(ep, |c| c.world.quota.quiet_at = 0.0);
    let qch = direct(&q, "ann");
    q.fake.push([say(&format!("Offered.\n{GROUP} Bo"))]);
    q.agent.send(qch, "hello", None).await.unwrap();
    assert_eq!(turn_events(&q).1.len(), 1);
}

#[tokio::test]
async fn a_find_offer_is_exactly_the_people_named_on_both_paths() {
    use api::views::ToolAction;
    let offered = |actions: &[ToolAction]| {
        actions
            .iter()
            .find_map(|a| match a {
                ToolAction::FindPeople { topic, persons } => Some((
                    topic.clone(),
                    persons.iter().map(|x| x.id.0.clone()).collect::<Vec<_>>(),
                )),
                _ => None,
            })
            .unwrap_or_default()
    };
    // Native tools: names in the order given; strangers, the speaker and repeats are left
    // out; nobody else is searched for.
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        call(
            "ask_host",
            json!({"find": ["Dee", "nobody", "ann", "bo", "dee"], "purpose": "plan a party"}),
        ),
        say("Dee and Bo would do it well."),
    ]);
    e.agent.send(ch, "a party?", None).await.unwrap();
    let (_, actions) = turn_events(&e);
    assert_eq!(
        offered(&actions),
        (
            "plan a party".to_owned(),
            vec!["dee".to_owned(), "bo".to_owned()]
        )
    );
    // Nobody on the roster: no offer at all.
    e.fake
        .push([call("ask_host", json!({"find": ["nobody"]})), say("Hm.")]);
    e.agent.send(ch, "again", None).await.unwrap();
    assert!(turn_events(&e).1.is_empty());

    // Emulated tools: the same line, with or without what it is about.
    let (e, ch) = emulated_env();
    e.fake
        .push([say(&format!("Dee would.\n{FIND} dee, Bo | plan a party"))]);
    e.agent.send(ch, "a party?", None).await.unwrap();
    let (streamed, actions) = turn_events(&e);
    assert!(!streamed.contains("plan a party"), "{streamed}");
    assert_eq!(
        offered(&actions),
        (
            "plan a party".to_owned(),
            vec!["dee".to_owned(), "bo".to_owned()]
        )
    );
    e.fake.push([say(&format!("Bo.\n{FIND} Bo"))]);
    e.agent.send(ch, "who?", None).await.unwrap();
    assert_eq!(
        offered(&turn_events(&e).1),
        (String::new(), vec!["bo".to_owned()])
    );
}

#[tokio::test]
async fn a_reply_that_runs_on_into_the_next_prompt_is_cut_and_its_find_line_still_counts() {
    let (e, ch) = emulated_env();
    let leaked = format!(
        "Bo would know.\n\n{FIND} Bo | a party\n\nDee answers too, after the others.\n\n\
         These passages may be unrelated to the question. Use one only if it really fits.\n\n\
         [#lore:abc]\n\n[1103-10-30 Fri 19:19, evening]"
    );
    e.fake.push([say(&leaked)]);
    e.agent.send(ch, "a party?", None).await.unwrap();
    let (streamed, actions) = turn_events(&e);
    assert_eq!(streamed.trim_end(), "Bo would know.", "{streamed}");
    assert!(
        matches!(
            actions.as_slice(),
            [api::views::ToolAction::FindPeople { topic, persons }]
                if topic == "a party" && persons.len() == 1 && persons[0].id.0 == "bo"
        ),
        "{actions:?}"
    );
    assert_eq!(
        e.agent.history(ch, None, 5).unwrap().last().unwrap().text,
        "Bo would know."
    );
}

#[tokio::test]
async fn a_find_line_naming_the_host_offers_to_invite_it_and_the_group_block_names_who_is_here() {
    use api::views::ToolAction;
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake
        .push([say(&format!("I can ask for it.\n{FIND} Hostess, Bo"))]);
    e.agent
        .send(g, "ann, can the Hostess join?", None)
        .await
        .unwrap();
    let (streamed, actions) = turn_events(&e);
    assert_eq!(streamed.trim_end(), "I can ask for it.");
    // Bo is here already; only the host is offered, as an invitation into this group.
    assert!(
        matches!(
            actions.as_slice(),
            [ToolAction::InviteToGroup { persons, .. }]
                if persons.len() == 1 && persons[0].id.0 == api::types::HOST_MEMBER
        ),
        "{actions:?}"
    );
    let log = log_bytes(&e.agent, g);
    assert!(log.contains("In this group with"), "{log}");
    assert!(log.contains("Nobody here can bring Hostess in"), "{log}");
}

#[tokio::test]
async fn a_malformed_proposal_line_is_speech_and_a_well_formed_one_never_stays_in_the_text() {
    let (e, ch) = emulated_env();
    let reply = format!("Mind the {FIND} mark.\n{FIND}");
    e.fake.push([say(&reply)]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let (streamed, actions) = turn_events(&e);
    assert!(actions.is_empty());
    assert_eq!(streamed, reply);
    assert_eq!(
        e.agent.history(ch, None, 5).unwrap().last().unwrap().text,
        reply
    );
    // A line in the middle of the text is speech too.
    let mid = format!("{FIND} steel\nand more");
    e.fake.push([say(&mid)]);
    e.agent.send(ch, "again", None).await.unwrap();
    let (streamed, actions) = turn_events(&e);
    assert!(actions.is_empty() && streamed == mid, "{streamed}");
    // Native tools: the prompt is silent about the line, but a model that writes it anyway
    // (a log opened where tools were emulated) does not leave it in its words.
    let n = env(WireApi::Chat);
    let nch = direct(&n, "ann");
    let line = format!("Hm.\n{FIND} steel");
    n.fake.push([say(&line)]);
    n.agent.send(nch, "hello", None).await.unwrap();
    let (streamed, actions) = turn_events(&n);
    assert!(
        actions.is_empty() && streamed.trim_end() == "Hm.",
        "{streamed}"
    );
    assert_eq!(
        n.agent.history(nch, None, 5).unwrap().last().unwrap().text,
        "Hm."
    );
    let body = String::from_utf8(n.fake.bodies()[0].clone()).unwrap();
    assert!(!body.contains("nothing happens until"));
}

#[tokio::test]
async fn the_host_uses_text_only_and_reads_a_fenced_call() {
    use api::views::ToolAction;
    let (e, _) = emulated_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let body = json!({"name": "find_people", "arguments": {"topic": "forge blade steel"}});
    e.fake.push([
        say(&format!("```tool_call\n{body}\n```")),
        say("Bo knows it."),
    ]);
    e.agent.send(host, "find me a smith", None).await.unwrap();
    assert!(e.fake.json()[0].get("tools").is_none());
    assert!(e.fake.json()[0].to_string().contains("find_people"));
    let (_, actions) = turn_events(&e);
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, ToolAction::FindPeople { persons, .. } if !persons.is_empty())),
        "{actions:?}"
    );
}

#[tokio::test]
async fn a_new_save_opens_with_the_hosts_welcome_once_and_without_a_model_call() {
    for (frontend, marker) in [
        (agent::Frontend::Terminal, "/talk"),
        (agent::Frontend::App, "Roster"),
    ] {
        // No endpoint at all: the welcome is the same.
        let e = env_with(api::endpoints::Endpoints::default(), |c| {
            c.frontend = frontend
        });
        let host = e.agent.with_world(|w| channel::host(w).unwrap());
        assert!(e.agent.presence(true).await.unwrap().host_spoke);
        let said = e.agent.history(host, None, 5).unwrap();
        assert_eq!(said.len(), 1);
        assert!(said[0].text.contains(marker), "{}", said[0].text);
        assert!(e.fake.bodies().is_empty());
        // Opening again says nothing more, and the host's own session can tell it again.
        assert!(!e.agent.presence(true).await.unwrap().host_spoke);
        assert_eq!(e.agent.history(host, None, 5).unwrap().len(), 1);
    }
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.frontend = agent::Frontend::Terminal
    });
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.agent.presence(true).await.unwrap();
    e.fake.push([say("It works like this.")]);
    e.agent
        .send(host, "how does this work?", None)
        .await
        .unwrap();
    let first = body_text(&e.fake.bodies()[0]);
    assert!(first.contains("I am Hostess. Try /talk"), "{first}");
    assert!(
        first.contains("You assist Doc."),
        "the host's manner is in its own session"
    );
}

#[tokio::test]
async fn pre_written_host_lines_have_no_unfilled_placeholder() {
    let e = env(WireApi::Responses);
    assert!(e.agent.presence(true).await.unwrap().host_spoke);
    let lines: Vec<String> = e.agent.with_world(|w| {
        let host = channel::host(w).unwrap();
        world::message::history(w, host, None, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect()
    });
    assert!(!lines.is_empty());
    for line in &lines {
        assert!(line.contains("Hostess"), "{line}");
        assert!(!line.contains('{') && !line.contains('}'), "{line}");
    }
}

#[tokio::test]
async fn one_named_person_is_a_talk_offer_never_a_group() {
    use agent::Event;
    use api::views::ToolAction;
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("create_group", json!({"members": ["ann", "ann"]})),
        call("find_people", json!({"topic": "ANN"})),
        say("Ann can be reached from the offer."),
    ]);
    e.agent.send(host, "find ann", None).await.unwrap();
    let actions: Vec<ToolAction> = e
        .sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            Event::ToolCalled(t) => Some(t.action),
            _ => None,
        })
        .collect();
    let offers = actions
        .iter()
        .filter(|a| {
            matches!(a, ToolAction::FindPeople { topic, persons }
                if topic.is_empty() && persons.len() == 1 && persons[0].id.0 == "ann")
        })
        .count();
    assert_eq!(offers, 2, "{actions:?}");
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, ToolAction::CreateGroup { .. })),
        "{actions:?}"
    );
    let groups: i64 = e.agent.with_world(|w| {
        w.query_row(
            "SELECT COUNT(*) FROM channel WHERE kind = 'group'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(groups, 0);
    let said = log_bytes(&e.agent, host);
    assert!(said.contains("No group exists"), "{said}");
}

// ---- the tool set: retrieval over two messages, ids, reading, reminders, group limits ----

#[tokio::test]
async fn a_new_question_does_not_inherit_the_previous_topic() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.agent.post(ch, "forge blade steel", None).unwrap();
    e.fake.push([say("a")]);
    e.agent
        .send(ch, "asteroids orbit distant planets silently", None)
        .await
        .unwrap();
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(
        !entry.contains("hammered the blade at the forge"),
        "{entry}"
    );
    assert!(entry.contains("Nothing came back for this."), "{entry}");
}

#[tokio::test]
async fn a_follow_up_is_searched_with_the_message_before_it() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.agent.post(ch, "forge blade steel", None).unwrap();
    e.fake.push([say("a")]);
    e.agent.send(ch, "and him?", None).await.unwrap();
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(entry.contains("hammered the blade at the forge"), "{entry}");

    // The follow-up alone finds nothing: the earlier message is what carried it.
    let alone = env(WireApi::Responses);
    let ch = direct(&alone, "ann");
    alone.fake.push([say("a")]);
    alone.agent.send(ch, "and him?", None).await.unwrap();
    let entry = list(&alone.fake.json()[0]).last().unwrap().to_string();
    assert!(entry.contains("Nothing came back for this."), "{entry}");
}

/// A host that may make many tool calls in one turn.
fn long_host() -> Env {
    env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.turn_loop.max_steps = 12;
    })
}

fn say_in(e: &Env, ch: ChannelId, who: Actor, text: &str, at: i64) {
    e.agent.with_world(|w| {
        world::message::append(w, ch, &who, text, None, None, at).unwrap();
    });
}

#[tokio::test]
async fn list_channels_gives_ids_and_recent_reads_one_conversation() {
    let e = long_host();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let ann = direct(&e, "ann");
    say_in(&e, ann, Actor::User, "hello there", T0);
    e.agent.with_world(|w| {
        let service = json!({"service": true});
        world::message::append(
            w,
            ann,
            &Actor::User,
            "service words",
            None,
            Some(&service),
            T0,
        )
        .unwrap();
    });
    say_in(&e, ann, Actor::Person(p("ann")), "good evening", T0 + 1000);
    let g = e
        .agent
        .create_group(&[p("ann"), p("dee")], Some("tea"))
        .unwrap();
    e.agent
        .with_world(|w| channel::set_name(w, g, Some("Tea club")).unwrap());
    say_in(&e, g, Actor::Person(p("dee")), "secret from dee", T0 + 2000);
    say_in(
        &e,
        g,
        Actor::Person(p("ann")),
        "from ann in group",
        T0 + 3000,
    );
    e.agent
        .with_world(|w| bond::set_mode(w, &p("dee"), Mode::Disabled).unwrap());
    e.fake.push([
        call("list_channels", json!({})),
        call("recent", json!({"channel": ann.0.to_string()})),
        call("recent", json!({"channel": g.0.to_string()})),
        call("recent", json!({"channel": "9999"})),
        call("recent", json!({"channel": host.0.to_string()})),
        say("ok"),
    ]);
    e.agent.send(host, "what is going on?", None).await.unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains(&format!("- {}: with", ann.0)), "{log}");
    assert!(
        log.contains(&format!("- {}: Tea club, group of", g.0)),
        "{log}"
    );
    assert!(
        log.contains("hello there") && log.contains("good evening"),
        "{log}"
    );
    assert!(log.contains(": from ann in group"), "{log}");
    assert!(!log.contains("service words"), "{log}");
    assert!(!log.contains("secret from dee"), "{log}");
    assert!(log.contains("Not found: 9999"), "{log}");
    assert!(log.contains("recent lines are for the others"), "{log}");
}

#[tokio::test]
async fn the_host_reads_a_passage_with_neighbours_and_not_a_disabled_persons() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.agent
        .with_world(|w| bond::set_mode(w, &p("bo"), Mode::Disabled).unwrap());
    e.fake.push([
        call("get_chunk", json!({"id": "u1", "neighbours": 1})),
        call("get_chunk", json!({"id": "u3"})),
        say("ok"),
    ]);
    e.agent
        .send(host, "what happened at tea?", None)
        .await
        .unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("poured the jasmine tea"), "{log}");
    assert!(
        log.contains("needs cooler water"),
        "the neighbour comes too: {log}"
    );
    assert!(!log.contains("hammered the blade"), "{log}");
    assert!(log.contains("Not found: u3"), "{log}");
    let tools = e.fake.json()[0]["tools"].to_string();
    assert!(tools.contains("get_chunk") && tools.contains("find_people"));
}

#[tokio::test]
async fn recent_returns_the_last_eight_lines_within_the_cap() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let ann = direct(&e, "ann");
    for i in 0..10 {
        let text = format!("msg{i} {}", "x".repeat(400));
        say_in(&e, ann, Actor::Person(p("ann")), &text, T0 + i * 1000);
    }
    e.fake.push([
        call("recent", json!({"channel": ann.0.to_string()})),
        say("ok"),
    ]);
    e.agent.send(host, "read it", None).await.unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("msg9 "), "the newest line stays");
    assert!(
        !log.contains("msg0 ") && !log.contains("msg1 "),
        "only eight"
    );
    assert!(
        !log.contains("msg2 "),
        "the cap drops the oldest of the eight"
    );
}

#[tokio::test]
async fn a_promise_is_a_due_plan_for_a_named_person_with_limits() {
    let e = long_host();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call(
            "promise",
            json!({"text": "call home", "due": "2099-01-01", "person": "ann"}),
        ),
        call(
            "promise",
            json!({"text": "x", "due": "next week", "person": "ann"}),
        ),
        call(
            "promise",
            json!({"text": "x", "due": "2001-01-01", "person": "ann"}),
        ),
        call(
            "promise",
            json!({"text": "x", "due": "2099-01-01", "person": "zzz"}),
        ),
        call(
            "promise",
            json!({"text": "x", "due": "2099-01-01", "person": "cy"}),
        ),
        say("ok"),
    ]);
    e.agent
        .send(host, "remind ann to call home", None)
        .await
        .unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("Reminder set: ann will bring it up"), "{log}");
    assert!(
        log.contains("Could not read the due time next week"),
        "{log}"
    );
    assert!(log.contains("has already passed"), "{log}");
    assert!(
        log.contains("Nobody on the roster answers to zzz."),
        "{log}"
    );
    assert!(log.contains("That colleague is not available."), "{log}");
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let [f] = facts.as_slice() else {
        panic!("{facts:?}")
    };
    assert_eq!((f.kind, f.text.as_str()), (FactKind::Plan, "call home"));
    assert!(f.due.is_some());
    assert_eq!(f.audience, Audience::Own(p("ann")));

    // It comes due as that person's opening.
    e.agent
        .with_world(|w| bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap());
    let now = e.clock.0.load(std::sync::atomic::Ordering::SeqCst);
    // Noon of the due day: outside the quiet hours, inside the grace.
    e.clock.advance(f.due.unwrap() - now + 12 * 3_600_000);
    e.fake.push([say("About calling home.")]);
    let opened = e.agent.on_event().await.unwrap();
    assert_eq!(opened.map(|o| o.0), Some(p("ann")));
    let entry = last_entry(&e);
    assert!(entry.contains("A plan has come due: call home"), "{entry}");

    // At most twenty wait at once.
    let full = env(WireApi::Chat);
    let host = full.agent.with_world(|w| channel::host(w).unwrap());
    full.agent.with_world(|w| {
        for i in 0..20 {
            let new = NewFact::plan(
                Actor::User,
                Audience::Own(p("ann")),
                world::Owner::User,
                i64::MAX / 2,
                format!("promise number {i}"),
            );
            fact::write(w, &new, 0).unwrap();
        }
    });
    full.fake.push([
        call(
            "promise",
            json!({"text": "one more", "due": "2099-01-01", "person": "ann"}),
        ),
        say("ok"),
    ]);
    full.agent.send(host, "remind ann", None).await.unwrap();
    let log = log_bytes(&full.agent, host);
    assert!(log.contains("20 reminders are already waiting"), "{log}");
}

#[tokio::test]
async fn the_hosts_groups_have_no_size_cap_are_named_by_purpose_and_reused_only_for_it() {
    let e = long_host();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let names = |e: &Env| -> Vec<Option<String>> {
        e.agent.with_world(|w| {
            let mut all: Vec<_> = channel::list(w)
                .unwrap()
                .into_iter()
                .filter(|c| c.kind == world::ChannelKind::Group)
                .map(|c| (c.id, c.name))
                .collect();
            all.sort();
            all.into_iter().map(|(_, n)| n).collect()
        })
    };
    e.fake.push([
        call(
            "create_group",
            json!({"members": ["ann", "bo", "dee", "a", "b", "c", "d"]}),
        ),
        call(
            "create_group",
            json!({"members": ["ann", "bo"], "purpose": "Plan a party"}),
        ),
        call(
            "create_group",
            json!({"members": ["bo", "ann"], "purpose": "plan a PARTY!"}),
        ),
        call("create_group", json!({"members": ["ann", "bo"]})),
        call(
            "create_group",
            json!({"members": ["ann", "bo"], "purpose": "Plan a trip"}),
        ),
        say("ok"),
    ]);
    e.agent.send(host, "groups", None).await.unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(
        !log.contains("people can be named here"),
        "no size cap; only unavailable people refuse: {log}"
    );
    assert_eq!(
        log.matches("already has exactly these people").count(),
        2,
        "{log}"
    );
    assert_eq!(
        names(&e),
        [
            Some("Plan a party".to_owned()),
            Some("Plan a trip".to_owned())
        ],
        "{}",
        log
    );
    // A group the user made by hand has no name: its title follows its members.
    let by_hand = e.agent.create_group(&[p("ann"), p("dee")], None).unwrap();
    assert_eq!(
        e.agent
            .with_world(|w| channel::get(w, by_hand).unwrap().name),
        None
    );
}

#[tokio::test]
async fn an_emulated_person_posts_a_line_into_a_group_and_the_others_answer() {
    let (e, ch) = emulated_env();
    let group = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("plan the tea"))
        .unwrap();
    e.fake.push([
        say("I will ask them.\n\u{21d2} say: plan the tea | How far along are you?"),
        say("Nearly done."),
    ]);
    e.agent
        .send(ch, "ask the group how it goes", None)
        .await
        .unwrap();
    // The direct chat shows only the reply; the line is not part of it.
    let direct_last = e.agent.history(ch, None, 5).unwrap();
    assert_eq!(direct_last.last().unwrap().text, "I will ask them.");
    // In the group, the line is her message and Bo answered it.
    let hist = e.agent.history(group, None, 5).unwrap();
    let said: Vec<_> = hist
        .iter()
        .map(|m| (m.author.clone(), m.text.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (
                agent::view::author(&Actor::Person(p("ann"))),
                "How far along are you?"
            ),
            (agent::view::author(&Actor::Person(p("bo"))), "Nearly done."),
        ]
    );
    // Bo was shown the line as Ann's, and the protocol was explained to Ann.
    let bodies = e.fake.bodies();
    assert!(
        body_text(&bodies[1]).contains("says in the group: How far along are you?"),
        "{}",
        body_text(&bodies[1])
    );
    assert!(body_text(&bodies[0]).contains("\u{21d2} say:"));
}

#[tokio::test]
async fn a_say_line_for_no_group_of_hers_posts_nothing() {
    let (e, ch) = emulated_env();
    let other = e
        .agent
        .create_group(&[p("bo"), p("dee")], Some("elsewhere"))
        .unwrap();
    e.fake
        .push([say("Yes.\n\u{21d2} say: elsewhere | Hello there")]);
    e.agent.send(ch, "tell them", None).await.unwrap();
    assert!(e.agent.history(other, None, 5).unwrap().is_empty());
    assert_eq!(
        e.agent.history(ch, None, 5).unwrap().last().unwrap().text,
        "Yes."
    );
}

fn diagnostics(e: &Env) -> String {
    std::fs::read_to_string(e._dir.0.join("logs/sermo.log")).unwrap_or_default()
}

#[tokio::test]
async fn an_idle_wrapup_that_fails_or_writes_nothing_leaves_a_line_and_stops_nothing() {
    let e = env(WireApi::Responses);
    let (ann, bo) = (direct(&e, "ann"), direct(&e, "bo"));
    e.fake.push([say("hi"), say("hello")]);
    e.agent.send(ann, "hello", None).await.unwrap();
    e.agent.send(bo, "hello", None).await.unwrap();
    e.clock.advance(31 * 60_000);
    // The first wrap-up fails, the second finds nothing to keep; both are on record and
    // the tick itself succeeds.
    e.fake.push([
        Reply::Fail("boom".into()),
        call("wrapup", json!({"facts": []})),
    ]);
    e.agent.tick(false).await.unwrap();
    let log = diagnostics(&e);
    assert!(log.contains("what=wrapup failed channel="), "{log}");
    assert!(log.contains("what=wrapup wrote nothing channel="), "{log}");
    assert_eq!(e.fake.left(), 0);
}

#[tokio::test]
async fn the_wrapup_asks_only_for_what_stays_worth_knowing() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([say("hi")]);
    e.agent
        .send(ch, "I start at dawn tomorrow", None)
        .await
        .unwrap();
    e.fake.push([call(
        "wrapup",
        json!({"facts": [{"kind": "fact", "text": "The user starts at dawn tomorrow."}]}),
    )]);
    e.agent.wrapup(ch).await.unwrap();
    let ask = list(e.fake.json().last().unwrap())
        .last()
        .unwrap()
        .to_string();
    assert!(
        ask.contains("worth knowing days from now")
            && ask.contains("Writing nothing is the normal result")
            && !ask.contains("even when small"),
        "{ask}"
    );
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap()).len(),
        1
    );
}

#[tokio::test]
async fn an_enabled_person_opens_on_a_tick_once_the_user_is_idle_and_not_before() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.agent
        .with_world(|w| bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap());
    e.fake.push([say("hi")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    // The user is still in the conversation.
    e.clock.advance(10 * 60_000);
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    // The window is hidden: the idle conversation is wrapped up, nobody opens.
    e.clock.advance(25 * 60_000);
    e.fake.push([call("wrapup", json!({"facts": []}))]);
    assert_eq!(e.agent.tick(false).await.unwrap(), None);
    // Talked with lately, he has no reason to drop by. After the days the settings give,
    // idle and about, the enabled person drops by on the first tick.
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    e.clock.advance(2 * 86_400_000);
    to_slot_of_part(&e, "23:00", "09:00");
    e.fake.push([say("Doc, have you a moment?")]);
    let opened = e.agent.tick(true).await.unwrap();
    assert_eq!(opened.map(|o| o.0), Some(p("ann")));
    let said = e.agent.history(ch, None, 5).unwrap();
    assert_eq!(said.last().unwrap().text, "Doc, have you a moment?");
    // Once a day for one person, and not planned again within the interval.
    e.clock.advance(2 * 3_600_000);
    e.fake.push([call("wrapup", json!({"facts": []}))]);
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    assert_eq!(e.fake.left(), 0);
}

#[tokio::test]
async fn an_enabled_group_that_fell_silent_gets_a_word_from_a_member() {
    let e = env(WireApi::Responses);
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("plan the tea"))
        .unwrap();
    e.agent.with_world(|w| {
        channel::set_mode(w, g, Mode::Enabled).unwrap();
        for who in ["ann", "bo"] {
            bond::set_mode(w, &p(who), Mode::Enabled).unwrap();
        }
        // The user spoke in it, so both have seen him lately: only the group is quiet.
        world::message::append(w, g, &Actor::User, "hi all", None, None, T0 - 1000).unwrap();
    });
    // Quiet hours have not begun and the group has been silent for the usual time.
    e.clock.advance(7 * 3_600_000);
    e.fake.push([say("Has anyone seen the tea?")]);
    let opened = e.agent.tick(true).await.unwrap();
    let (who, ch) = opened.expect("a word in the group");
    assert_eq!(ch, g);
    assert!([p("ann"), p("bo")].contains(&who));
    let last = e.agent.history(g, None, 5).unwrap().pop().unwrap();
    assert_eq!(last.text, "Has anyone seen the tea?");
}

#[tokio::test]
async fn a_deleted_group_is_not_listed_read_posted_into_or_offered_again() {
    let e = env(WireApi::Chat);
    let ann = direct(&e, "ann");
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("plan the tea"))
        .unwrap();
    e.agent.with_world(|w| {
        world::message::append(w, g, &Actor::User, "tea at five", None, None, T0 - 1000).unwrap();
    });
    // A memory of what was said there stays with the people who were there.
    e.agent.with_world(|w| {
        fact::write(
            w,
            &NewFact::new(
                Actor::Person(p("ann")),
                Audience::Participants(g),
                FactKind::Fact,
                "Tea at five was agreed",
            ),
            T0,
        )
        .unwrap();
        channel::delete_group(w, g, T0).unwrap();
    });
    // Her direct chat starts after the deletion: no group in the block, no line goes there.
    e.fake
        .push([say("Of course.\n\u{21d2} say: plan the tea | Hello")]);
    e.agent
        .send(ann, "tell the tea group hi", None)
        .await
        .unwrap();
    assert!(!log_bytes(&e.agent, ann).contains("also in these groups"));
    assert!(e.agent.history(g, None, 5).unwrap().is_empty());
    // The host neither lists nor reads it, and the same people and purpose make a new one.
    e.fake.push([
        call("list_channels", json!({})),
        call("recent", json!({"channel": g.0.to_string()})),
        call(
            "create_group",
            json!({"members": ["ann", "bo"], "purpose": "plan the tea"}),
        ),
        say("ok"),
    ]);
    e.agent.send(host, "what do I have", None).await.unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("Not found:"), "{log}");
    assert!(!log.contains("already has exactly these people"), "{log}");
    assert!(!log.contains(&format!("- {}: plan the tea", g.0)), "{log}");
    let live = e.agent.with_world(|w| {
        channel::list(w)
            .unwrap()
            .into_iter()
            .filter(|c| c.kind == world::ChannelKind::Group)
            .count()
    });
    assert_eq!(live, 1);
    // Her memory of the deleted group stays.
    assert_eq!(
        e.agent
            .with_world(|w| fact::all(w, false).unwrap())
            .iter()
            .filter(|f| f.text.contains("Tea at five"))
            .count(),
        1
    );
}

// ---- one clock, empty turns, the host's own reminders and posts ----

/// A corpus whose in-world year is 923 before the real one, with the host able to take
/// several steps.
fn offset_env() -> Env {
    env_in(
        corpus_with(false, 923),
        World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |c| c.agent.turn_loop.max_steps = 6,
    )
}

fn host_texts(e: &Env) -> Vec<(api::types::Author, String)> {
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    texts(e, host)
}

#[tokio::test]
async fn a_due_written_in_the_world_calendar_fires_at_the_real_time() {
    let e = offset_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    // T0 is 2026-03-10 12:00, which the context line calls year 1103.
    e.fake.push([
        call(
            "promise",
            json!({"text": "tea", "due": "1103-03-11T09:00", "person": "ann"}),
        ),
        call(
            "promise",
            json!({"text": "cake", "due": "2026-03-12T09:00", "person": "ann"}),
        ),
        call(
            "promise",
            json!({"text": "old", "due": "1103-03-09", "person": "ann"}),
        ),
        say("ok"),
    ]);
    e.agent.send(host, "remind ann", None).await.unwrap();
    let log = log_bytes(&e.agent, host);
    assert!(log.contains("has already passed"), "{log}");
    assert!(
        log.contains("context") || log.contains("1103-03-10"),
        "{log}"
    );
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let due = |text: &str| facts.iter().find(|f| f.text == text).and_then(|f| f.due);
    assert_eq!(due("tea"), Some(T0 + 21 * 3_600_000));
    assert_eq!(due("cake"), Some(T0 + 45 * 3_600_000));
    assert_eq!(due("old"), None);

    // It is not due before that real time, and opens right after it.
    e.agent
        .with_world(|w| bond::set_mode(w, &p("ann"), Mode::Enabled).unwrap());
    e.clock.advance(20 * 3_600_000);
    assert!(e.agent.on_event().await.unwrap().is_none());
    e.clock.advance(2 * 3_600_000);
    e.fake.push([say("About the tea.")]);
    assert_eq!(
        e.agent.on_event().await.unwrap().map(|o| o.0),
        Some(p("ann"))
    );
}

#[tokio::test]
async fn a_wrapup_plan_in_the_world_calendar_is_stored_in_the_real_one() {
    let e = offset_env();
    let ch = direct(&e, "ann");
    e.fake.push([
        say("See you tomorrow at nine."),
        call(
            "wrapup",
            json!({"facts": [{"kind": "plan", "text": "Tea tomorrow", "due": "1103-03-11T09:00"}]}),
        ),
    ]);
    e.agent
        .send(ch, "tea tomorrow at nine?", None)
        .await
        .unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let tea = facts.iter().find(|f| f.text == "Tea tomorrow").unwrap();
    assert_eq!(tea.kind, FactKind::Plan);
    assert_eq!(tea.due, Some(T0 + 21 * 3_600_000));
}

#[tokio::test]
async fn a_turn_that_ends_without_words_stores_no_message() {
    // This wire keeps automatic tool selection even at the final step.
    let e = env_with(endpoints(WireApi::Messages, true, None), |c| {
        c.agent.turn_loop.max_steps = 1;
    });
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    // The only step ends on a tool call, with no text.
    e.fake.push([call("list_channels", json!({}))]);
    e.agent.send(host, "what do I have", None).await.unwrap();
    let said = host_texts(&e);
    assert!(
        said.iter().all(|(a, _)| *a == api::types::Author::User),
        "{said:?}"
    );
    // A person's too.
    let ann = direct(&e, "ann");
    e.fake.push([call("search", json!({"query": "tea"}))]);
    e.agent.send(ann, "hello", None).await.unwrap();
    assert!(
        texts(&e, ann)
            .iter()
            .all(|(a, _)| *a == api::types::Author::User)
    );
}

#[tokio::test]
async fn an_offer_with_no_words_gets_the_fixed_line() {
    // This wire keeps automatic tool selection even at the final step.
    let e = env_with(endpoints(WireApi::Messages, true, None), |c| {
        c.agent.turn_loop.max_steps = 1;
    });
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake
        .push([call("find_people", json!({"topic": "forge blade"}))]);
    e.agent.send(host, "who knows steel", None).await.unwrap();
    let said = host_texts(&e);
    assert_eq!(
        said.last().map(|(_, t)| t.as_str()),
        Some("Here is what I suggest.")
    );
}

#[tokio::test]
async fn a_host_turn_on_the_digest_can_read_and_then_write() {
    let e = env(WireApi::Chat);
    let ann = direct(&e, "ann");
    say_in(&e, ann, Actor::User, "hello", T0);
    e.agent.presence(true).await.unwrap();
    e.clock.advance(31 * 60_000);
    e.fake
        .push([call("list_channels", json!({})), say("Ann has a birthday.")]);
    let out = e.agent.presence(false).await.unwrap();
    assert!(out.host_spoke);
    assert_eq!(
        host_texts(&e).last().map(|(_, t)| t.as_str()),
        Some("Ann has a birthday.")
    );
}

#[tokio::test]
async fn birthdays_come_from_the_roster_by_day() {
    let e = offset_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("birthdays", json!({})),
        call("birthdays", json!({"date": "1103-03-10"})),
        call("birthdays", json!({"date": "05-05"})),
        call("birthdays", json!({"date": "someday"})),
        say("ok"),
    ]);
    e.agent
        .send(host, "who has a birthday", None)
        .await
        .unwrap();
    let log = log_bytes(&e.agent, host);
    assert_eq!(log.matches("Birthdays on 03-10:").count(), 2, "{log}");
    assert!(log.contains("- ann (ann)"), "{log}");
    assert!(
        log.contains("Nobody on the roster has a birthday on 05-05."),
        "{log}"
    );
    assert!(log.contains("Could not read the day someday"), "{log}");
}

#[tokio::test]
async fn the_hosts_own_reminder_posts_in_the_group_and_reports_back() {
    let e = offset_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent
        .with_world(|w| channel::add_participant(w, g, &Actor::Host).unwrap());
    e.fake.push([
        call(
            "promise",
            json!({"text": "ask the group about the party", "due": "1103-03-10T14:00"}),
        ),
        say("I will ask them then."),
    ]);
    e.agent.send(host, "remind yourself", None).await.unwrap();
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let [f] = facts.as_slice() else {
        panic!("{facts:?}")
    };
    assert_eq!(
        (f.author.clone(), f.due),
        (Actor::Host, Some(T0 + 2 * 3_600_000))
    );
    // Not due yet: nothing happens.
    assert!(e.agent.tick(false).await.unwrap().is_none());
    assert_eq!(e.fake.bodies().len(), 2);

    // Due: the host takes a turn, posts, the members answer, and the host reports.
    e.clock.advance(3 * 3_600_000);
    e.fake.push([
        call(
            "post",
            json!({"channel": g.to_string(), "text": "How is the party going?"}),
        ),
        say("I asked the group."),
        say("Ann: the cake is ready."),
        say("Bo: the gifts are bought."),
        say("They say the cake is ready and the gifts are bought."),
    ]);
    e.agent.tick(false).await.unwrap();
    let in_group = texts(&e, g);
    assert_eq!(in_group[0].0, api::types::Author::Host, "{in_group:?}");
    assert_eq!(in_group[0].1, "How is the party going?");
    assert_eq!(in_group.len(), 3, "{in_group:?}");
    let said: Vec<String> = host_texts(&e).into_iter().map(|(_, t)| t).collect();
    assert_eq!(
        said.last().map(String::as_str),
        Some("They say the cake is ready and the gifts are bought.")
    );
    assert!(said.contains(&"I asked the group.".to_owned()), "{said:?}");
    let report = last_entry(&e);
    assert!(report.contains("the cake is ready"), "{report}");
    // Acted on once.
    let before = e.fake.bodies().len();
    e.clock.advance(60_000);
    e.agent.tick(false).await.unwrap();
    assert_eq!(e.fake.bodies().len(), before);
}

#[tokio::test]
async fn the_host_posts_only_into_a_group_it_is_in() {
    let e = offset_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([
        call("post", json!({"channel": g.to_string(), "text": "hi"})),
        say("I cannot."),
    ]);
    e.agent.send(host, "tell the group hi", None).await.unwrap();
    assert!(log_bytes(&e.agent, host).contains("not a member of the group"));
    assert!(texts(&e, g).is_empty());
}

#[tokio::test]
async fn the_host_may_quote_a_line_of_the_group_it_posts_in() {
    let e = offset_env();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent
        .with_world(|w| channel::add_participant(w, g, &Actor::Host).unwrap());
    e.fake.push([say("Ann here.")]);
    e.agent.send(g, "ann, hello", None).await.unwrap();
    let line = e.agent.history(g, None, 5).unwrap()[0].clone();
    e.fake.push([
        call(
            "post",
            json!({
                "channel": g.to_string(),
                "text": "Back to that.",
                "reply_to": format!("[#msg{}]", line.id.0),
                "report_back": false,
            }),
        ),
        say("Posted."),
        say("Ann: fine."),
        say("Bo: sure."),
    ]);
    e.agent.send(host, "tell the group", None).await.unwrap();
    let posted = e
        .agent
        .history(g, None, 10)
        .unwrap()
        .into_iter()
        .find(|m| m.text == "Back to that.")
        .unwrap();
    assert_eq!(posted.reply.unwrap().text, "ann, hello");
}

#[tokio::test]
async fn a_mention_or_a_reply_addresses_that_member() {
    let e = env(WireApi::Chat);
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake
        .push([say("Bo here."), say("Ann here."), say("Because.")]);
    e.agent
        .send(g, "@bo what do you think?", None)
        .await
        .unwrap();
    e.agent.send(g, "@ann and you?", None).await.unwrap();
    let hist = e.agent.history(g, None, 10).unwrap();
    let person = |m: &api::views::Message| match &m.author {
        api::types::Author::Person { id } => id.0.clone(),
        other => format!("{other:?}"),
    };
    assert_eq!(
        (person(&hist[1]), person(&hist[3])),
        ("bo".into(), "ann".into())
    );
    // Ann spoke last, but answering Bo's line speaks to Bo.
    let posted = e
        .agent
        .post_reply(g, "and why?", None, Some(raw_id(&hist[1])))
        .unwrap();
    e.agent.respond(posted).await.unwrap();
    let hist = e.agent.history(g, None, 10).unwrap();
    let last = hist.last().unwrap();
    assert_eq!(
        (last.text.as_str(), person(last)),
        ("Because.", "bo".into())
    );
}

#[tokio::test]
async fn a_group_is_told_whether_the_host_is_there_and_a_find_names_it() {
    use agent::Event;
    use api::views::ToolAction;
    let e = offset_env();
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.fake.push([
        call("ask_host", json!({"find": ["Hostess"]})),
        say("Shall we ask Hostess?"),
    ]);
    e.agent
        .send(g, "ann, can the host help?", None)
        .await
        .unwrap();
    let log = log_bytes(&e.agent, g);
    assert!(log.contains("Hostess is not in this group."), "{log}");
    let invited: Vec<_> = e
        .sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            Event::ToolCalled(t) => Some(t.action),
            _ => None,
        })
        .collect();
    assert!(
        invited.iter().any(|a| matches!(
            a,
            ToolAction::InviteToGroup { persons, .. }
                if persons.iter().any(|x| x.id.0 == api::types::HOST_MEMBER)
        )),
        "{invited:?}"
    );

    let there = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent
        .with_world(|w| channel::add_participant(w, there, &Actor::Host).unwrap());
    e.fake.push([say("Ann here.")]);
    e.agent.send(there, "ann, hello", None).await.unwrap();
    assert!(log_bytes(&e.agent, there).contains("Hostess is in this group."));
}

// ---- away mode ----

fn host_commitment(e: &Env, text: &str, due: i64) {
    e.agent.with_world(|w| {
        let new = NewFact::plan(Actor::Host, Audience::World, world::Owner::Both, due, text);
        fact::write(w, &new, T0 - 3_600_000).unwrap();
    });
}

#[tokio::test]
async fn while_away_nothing_starts_and_the_return_gives_one_line_without_a_model_call() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.agent
        .with_world(|w| world::away::begin(w, T0).map(drop).unwrap());
    host_commitment(&e, "water the plants", T0 + 3_600_000);
    e.agent.with_world(|w| {
        let theirs = NewFact::plan(
            Actor::Person(p("ann")),
            Audience::Participants(ch),
            world::Owner::Both,
            T0 + 3_600_000,
            "Tea together at noon",
        );
        fact::write(w, &theirs, T0).unwrap();
    });
    e.clock.advance(2 * 3_600_000);
    // A reminder, an event seed and the daily planning all stay quiet: no model call.
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    assert_eq!(e.agent.on_event().await.unwrap(), None);
    assert_eq!(e.agent.on_daily().await.unwrap(), None);
    assert!(e.fake.bodies().is_empty());
    assert!(meter(&e.agent).is_empty());
    assert!(host_texts(&e).is_empty(), "{:?}", host_texts(&e));
    assert!(e.sink.take().iter().all(|ev| !matches!(
        ev,
        agent::Event::MessageAdded(_) | agent::Event::Notification(_)
    )));

    // Back: one fixed line for what the user asked of the host; the person's own promise
    // is spent; nothing replays and no model is called.
    assert!(e.agent.end_away(false).unwrap());
    assert!(!e.agent.end_away(false).unwrap());
    let said = host_texts(&e);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].1, "While you were away: water the plants");
    // What was told on return is kept; the person's own, who could not bring it up, lapsed.
    let outcomes = e.agent.with_world(|w| {
        fact::all(w, false)
            .unwrap()
            .into_iter()
            .map(|f| f.outcome)
            .collect::<Vec<_>>()
    });
    assert_eq!(
        outcomes,
        [Some(world::Outcome::Raised), Some(world::Outcome::Lapsed)]
    );
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    assert_eq!(e.agent.on_event().await.unwrap(), None);
    assert!(e.fake.bodies().is_empty());
    assert_eq!(host_texts(&e).len(), 1);
}

#[tokio::test]
async fn writing_ends_away_and_a_due_reminder_is_said_before_the_reply() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.agent
        .with_world(|w| world::away::begin(w, T0).map(drop).unwrap());
    host_commitment(&e, "call home", T0 + 60_000);
    e.clock.advance(3_600_000);
    e.fake.push([say("Welcome back.")]);
    e.agent.send(ch, "I am back", None).await.unwrap();
    assert!(!e.agent.with_world(|w| world::away::is_away(w).unwrap()));
    assert!(e.sink.take().iter().any(|ev| matches!(
        ev,
        agent::Event::AwayChanged(a) if !a.away && a.by_message
    )));
    assert_eq!(
        host_texts(&e).last().map(|t| t.1.as_str()),
        Some("While you were away: call home")
    );
    // Delivered by the line, not again by a reminder turn.
    assert_eq!(e.agent.tick(true).await.unwrap(), None);
    assert_eq!(e.fake.bodies().len(), 1);
}

#[tokio::test]
async fn the_low_match_line_is_said_once_to_a_segment() {
    let mut weak = retrieve();
    weak.confidence.low_top1 = 1000.0;
    weak.confidence.high_top1 = 1000.0;
    let e = env_retrieving(endpoints(WireApi::Chat, true, None), weak, |_| {});
    let ch = direct(&e, "ann");
    e.fake.push([say("a"), say("b")]);
    e.agent.send(ch, "jasmine tea", None).await.unwrap();
    e.agent.send(ch, "forge blade", None).await.unwrap();
    let json = e.fake.json();
    let first = list(&json[0]).last().unwrap().to_string();
    let second = list(&json[1]).last().unwrap().to_string();
    assert!(first.contains("may be unrelated"), "{first}");
    assert!(!second.contains("may be unrelated"), "{second}");
    assert!(second.contains("Bo "), "the passages still come: {second}");
}

#[tokio::test]
async fn the_context_line_names_yesterday_and_the_day_before() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let entry = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(entry.contains("yesterday was "), "{entry}");
    assert!(entry.contains("the day before "), "{entry}");
}

/// A corpus whose table marks the day after T0 (major) and the day after that (minor), with
/// the wording for it.
fn holiday_env(table: Option<&str>) -> Env {
    env_in(
        corpus_holidays(false, 0, table),
        World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |_| {},
    )
}

const HOLIDAYS: &str = r#"[
  {"date":"2026-03-10","name":"Lantern Day","note":"lamps in the street"},
  {"date":"2026-03-11","name":"Big Day","major":true},
  {"date":"2026-03-12","name":"Small Day"}
]"#;

#[tokio::test]
async fn the_context_line_names_the_holiday_of_the_day_and_the_eve_of_a_major_one() {
    let e = holiday_env(Some(HOLIDAYS));
    let ch = direct(&e, "ann");
    e.fake.push([say("a"), say("b"), say("c"), say("d")]);
    // 03-10: a holiday with a note; tomorrow's is not announced when today has its own.
    e.agent.send(ch, "one", None).await.unwrap();
    // 03-11: a major one on the day.
    e.clock.advance(24 * 3_600_000);
    e.agent.send(ch, "two", None).await.unwrap();
    // 03-12: a minor one on the day. 03-13: none.
    e.clock.advance(24 * 3_600_000);
    e.agent.send(ch, "three", None).await.unwrap();
    e.clock.advance(24 * 3_600_000);
    e.agent.send(ch, "four", None).await.unwrap();
    let t = user_texts(&e);
    assert!(
        t[0].contains("(today is Lantern Day, lamps in the street)"),
        "{}",
        t[0]
    );
    assert!(!t[0].contains("tomorrow"), "{}", t[0]);
    assert!(t[1].contains("(today is Big Day)"), "{}", t[1]);
    assert!(t[2].contains("(today is Small Day)"), "{}", t[2]);
    assert!(
        !t[3].contains("today is") && !t[3].contains("tomorrow"),
        "{}",
        t[3]
    );
}

#[tokio::test]
async fn only_a_major_holiday_is_announced_the_day_before() {
    let table = r#"[{"date":"2026-03-11","name":"Big Day","major":true},{"date":"2026-03-12","name":"Small Day"}]"#;
    let e = holiday_env(Some(table));
    let ch = direct(&e, "ann");
    e.fake.push([say("a"), say("b")]);
    e.agent.send(ch, "one", None).await.unwrap();
    e.clock.advance(24 * 3_600_000);
    e.agent.send(ch, "two", None).await.unwrap();
    let t = user_texts(&e);
    assert!(t[0].contains("(tomorrow is Big Day)"), "{}", t[0]);
    // The day before a minor one says nothing; the major one is on the day itself.
    assert!(
        t[1].contains("(today is Big Day)") && !t[1].contains("Small Day"),
        "{}",
        t[1]
    );
}

#[tokio::test]
async fn a_corpus_without_a_holiday_table_has_no_holidays() {
    let e = holiday_env(None);
    let ch = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let t = user_texts(&e);
    assert!(
        !t[0].contains("today is") && !t[0].contains("tomorrow"),
        "{}",
        t[0]
    );
}

#[tokio::test]
async fn material_comes_back_in_full_after_the_log_rolled_over() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.roll.k = 10.0
    });
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Cooler water."),
        call(
            "wrapup",
            json!({"facts": [], "summary": "They talked about brewing tea."}),
        ),
        say("Again: cooler."),
    ]);
    e.agent
        .send(ch, "how should I brew jasmine tea?", None)
        .await
        .unwrap();
    e.agent
        .send(ch, "jasmine tea once more?", None)
        .await
        .unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 2);
    let bodies = e.fake.bodies();
    let new_turn = body_text(&bodies[2]);
    // The first segment's material is gone from the new log, so it is sent again in
    // full and not as a bare id.
    assert!(new_turn.contains("poured the jasmine tea"), "{new_turn}");
}

#[tokio::test]
async fn a_question_about_the_speakers_past_searches_their_own_units() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("a"), say("b")]);
    e.agent.send(ch, "jasmine forge blade", None).await.unwrap();
    let general = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(general.contains("Bo hammered the blade"), "{general}");
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("a")]);
    e.agent
        .send(ch, "about your past jasmine forge blade", None)
        .await
        .unwrap();
    let own = list(&e.fake.json()[0]).last().unwrap().to_string();
    assert!(own.contains("jasmine tea"), "{own}");
    assert!(!own.contains("Bo hammered the blade"), "{own}");
}

#[tokio::test]
async fn a_wrapup_that_leaves_the_segment_going_is_cut_off_again_so_the_next_one_is_whole() {
    let e = env(WireApi::Responses);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("Mm."),
        call("wrapup", json!({"facts": []})),
        say("Mm again."),
        call("wrapup", json!({"facts": []})),
    ]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    e.agent.send(ch, "hello again", None).await.unwrap();
    e.agent.wrapup(ch).await.unwrap();
    let bodies = e.fake.bodies();
    assert_eq!(bodies.len(), 4);
    // The turns form one chain: the first wrap-up's request and answer were cut off, so
    // the next turn extends the turn before it, not the wrap-up.
    assert_prefix_chain(&[bodies[0].clone(), bodies[2].clone()]);
    let next = body_text(&bodies[2]);
    assert!(
        !next.contains("Writing nothing is the normal result"),
        "{next}"
    );
    // Each wrap-up is the whole instruction, said once, since the model never sees the
    // one before it.
    let last = body_text(bodies.last().unwrap());
    assert_eq!(
        last.matches("Writing nothing is the normal result").count(),
        1
    );
    assert_eq!(
        last.matches("only what is new since the last one").count(),
        0
    );
}

#[tokio::test]
async fn recollection_reaches_a_shared_note_outside_the_opening_without_copying_a_private_one() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.opening.memories = 0
    });
    let ch = direct(&e, "ann");
    let other = direct(&e, "bo");
    e.agent.with_world(|w| {
        for (channel, who, line) in [
            (ch, "ann", "The lantern signal was green."),
            (other, "bo", "The lantern signal was blue."),
        ] {
            let note = NewFact::new(
                Actor::Person(p(who)),
                Audience::Participants(channel),
                FactKind::Event,
                line,
            );
            fact::write(w, &note, T0 - 1000).unwrap();
        }
    });
    e.fake.push([say("Green."), say("Yes.")]);
    e.agent
        .send(ch, "Remember when we chose a lantern signal?", None)
        .await
        .unwrap();
    let raw = last_entry(&e);
    assert!(
        raw.contains("signal was green") && !raw.contains("signal was blue"),
        "{raw}"
    );
    e.agent
        .send(ch, "Tell me about jasmine tea.", None)
        .await
        .unwrap();
    assert!(
        !e.fake.json()[1]
            .to_string()
            .contains("for this recollection")
    );
}

#[tokio::test]
async fn opening_and_review_keep_the_nearest_local_plan_and_ignore_guessed_ids() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.opening.memories = 1;
        c.world.wrapup.plans = 1;
    });
    let ch = direct(&e, "ann");
    let group = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("Other"))
        .unwrap();
    let soon = write_plan(&e, ch, "Repair the broken clock", T0 + 2000);
    let later = write_plan(&e, ch, "Meet at the tower", T0 + 5000);
    let elsewhere = write_plan(&e, group, "Buy red flags", T0 + 1000);
    e.agent.with_world(|w| {
        assert!(fact::can_see(w, &p("ann"), elsewhere).unwrap());
        fact::raise(w, soon).unwrap();
    });
    e.fake.push([
        say("The clock works."),
        call(
            "wrapup",
            json!({"facts":[],"plans":[
                {"id":later.0,"state":"done"},{"id":elsewhere.0,"state":"done"},
                {"id":soon.0,"state":"done"},{"id":soon.0,"state":"dropped"}
            ]}),
        ),
    ]);
    e.agent.send(ch, "Hello.", None).await.unwrap();
    let first = e.fake.json()[0].to_string();
    assert!(
        first.contains("broken clock") && !first.contains("tower") && !first.contains("red flags")
    );
    e.agent.wrapup(ch).await.unwrap();
    let listed = last_entry(&e);
    assert!(
        listed.contains("broken clock")
            && !listed.contains("tower")
            && !listed.contains("red flags")
    );
    assert_eq!(outcome_of(&e, soon), Some(world::Outcome::Done));
    assert_eq!(outcome_of(&e, later), None);
    assert_eq!(outcome_of(&e, elsewhere), None);
}

#[tokio::test]
async fn completing_a_plan_refreshes_its_status_once_and_keeps_recent_speech() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    let id = write_plan(&e, ch, "Repair the clock", T0 + 2000);
    e.fake
        .push([say("Good morning."), say("Yes."), say("All set.")]);
    e.agent.send(ch, "Hello.", None).await.unwrap();
    e.agent
        .with_world(|w| fact::settle(w, id, world::Outcome::Done).unwrap());
    e.agent.send(ch, "How are you?", None).await.unwrap();
    e.agent.send(ch, "Thanks.", None).await.unwrap();
    let requests = e.fake.json();
    assert_eq!(requests.len(), 3);
    assert!(!requests[0].to_string().contains(", done)"));
    for req in &requests[1..] {
        let text = req.to_string();
        assert!(text.contains("Good morning.") && text.contains(", done)"));
    }
    assert_prefix_chain(&e.fake.bodies()[1..]);
}

#[tokio::test]
async fn wrapup_sees_the_proposed_owner_without_turning_a_refusal_into_a_plan() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    for (words, expected) in [
        (
            "You pick the book.",
            Some(r#""proposed_owner":{"person":"ann"}"#),
        ),
        (
            "I'll pick the book.",
            Some(r#""proposed_owner":{"user":"Doc"}"#),
        ),
        ("I'll pick the book, you bring tea.", None),
        ("Let's decide later.", None),
    ] {
        e.fake
            .push([say("I can't."), call("wrapup", json!({"facts":[]}))]);
        e.agent
            .send(ch, &format!("Let's meet here tomorrow. {words}"), None)
            .await
            .unwrap();
        assert!(!last_entry(&e).contains("proposed_owner"));
        e.agent.wrapup(ch).await.unwrap();
        let entry = last_entry(&e).replace(r#"\""#, "\"");
        match expected {
            Some(owner) => assert!(
                entry.contains(owner)
                    && entry.contains("[#msg")
                    && entry.contains(r#""proposed_by":{"user":"Doc"}"#),
                "{entry}"
            ),
            None => assert!(!entry.contains("proposed_owner"), "{entry}"),
        }
        assert!(
            e.agent
                .with_world(|w| fact::review_plans(w, ch, &p("ann"), 8).unwrap())
                .is_empty()
        );
    }
}
