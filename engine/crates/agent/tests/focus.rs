//! Exercise automatic search against the request body the endpoint actually sees.
mod common;

use api::endpoints::WireApi;
use common::*;
use folio::fixture::{Builder, UnitSpec};
use serde_json::{Value, json};
use world::World;

fn entry(e: &Env, turn: usize) -> String {
    let request = &e.fake.json()[turn];
    list(request).last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn no_material(line: &str) {
    assert!(!line.contains("Nothing came back"), "{line}");
    assert!(!line.contains("may be unrelated"), "{line}");
    assert_eq!(line.matches("[#").count(), 1, "only the message id: {line}");
}

#[tokio::test]
async fn a_greeting_company_and_preferences_do_not_attach_search_results() {
    for group in [false, true] {
        let e = env(WireApi::Chat);
        let ch = if group {
            e.agent.create_group(&[p("ann"), p("bo")], None).unwrap()
        } else {
            e.agent.open_direct(&p("ann")).unwrap()
        };
        e.agent.post(ch, "forge blade steel", None).unwrap();
        let messages = [
            "Hello!",
            "Hi, how are you?",
            "I'm tired. Sit with me for a bit.",
            "I prefer jasmine tea without sugar.",
            "Please remember that I like jasmine tea.",
        ];
        for (i, message) in messages.iter().enumerate() {
            let text = if group {
                format!("Ann, {message}")
            } else {
                message.to_string()
            };
            e.fake.push([say("Sure.")]);
            e.agent.send(ch, &text, None).await.unwrap();
            let line = entry(&e, i);
            assert!(line.contains(&text), "{line}");
            no_material(&line);
        }
        // Plain turns retain the usual menu. Replies about the current
        // speaker and quiet company do not need an external search.
        assert_prefix_chain(&e.fake.bodies()[..2]);
        for body in &e.fake.json()[2..] {
            assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
        }
    }
}

#[tokio::test]
async fn a_followup_uses_its_topic_or_quoted_message_and_a_switch_stands_alone() {
    for (query, quoted, forge) in [
        ("and him?", false, true),
        ("why?", true, false),
        ("New topic: jasmine tea", false, false),
        (
            "We discussed forge blade steel. New topic: jasmine tea",
            false,
            false,
        ),
        (
            "I like forge blade steel. Please check jasmine tea",
            false,
            false,
        ),
        ("jasmine tea", false, false),
    ] {
        let e = env(WireApi::Chat);
        let ch = e.agent.open_direct(&p("ann")).unwrap();
        let tea = e.agent.post(ch, "jasmine tea", None).unwrap();
        e.agent.post(ch, "forge blade steel", None).unwrap();
        e.agent.post(ch, "then?", None).unwrap();
        let posted = e
            .agent
            .post_reply(ch, query, None, quoted.then_some(tea.message))
            .unwrap();
        e.fake.push([say("Sure.")]);
        e.agent.respond(posted).await.unwrap();
        let line = entry(&e, 0);
        assert_eq!(line.contains("hammered the blade"), forge, "{line}");
        assert_eq!(line.contains("poured the jasmine tea"), !forge, "{line}");
    }
}

fn fixture(wording: Value, chunks: &[(&str, &str)], low: bool) -> Env {
    let mut b = Builder::new().manifest("wording", &wording.to_string());
    b.person("ann", None);
    b.conn()
        .execute(
            "INSERT INTO prompts(subject, slot, body) VALUES ('ann', 'system', 'You are ann.')",
            [],
        )
        .unwrap();
    for (i, (page, text)) in chunks.iter().enumerate() {
        let id = format!("unit{i}");
        b.unit(UnitSpec {
            id: &id,
            template: "dialogue",
            persons: &["ann"],
            page,
            text,
            ..Default::default()
        });
        b.scope("ann", &id, "self");
    }
    let mut params = retrieve();
    // The shared term appears in every row of the small test index.
    let threshold = if low { 1000.0 } else { 0.0 };
    params.confidence.low_top1 = threshold;
    params.confidence.high_top1 = threshold;
    env_in(
        b.finish(),
        World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        params,
        |_| {},
    )
}

#[tokio::test]
async fn corpus_cues_suppress_everyday_chinese_but_allow_explicit_lookups() {
    let e = fixture(
        json!({
            "harness.smalltalk": "你好|您好",
            "harness.company": "陪我|坐一会",
            "harness.preference": "我一直都喜欢|记得下次",
            "harness.followup": "然后呢|接着讲",
            "harness.switch": "换个话题",
            "harness.lookup": "查一下|查证",
        }),
        &[("tea", "jasmine tea served at dawn")],
        false,
    );
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.agent.post(ch, "jasmine tea", None).unwrap();
    let messages = [
        "你好",
        "今天有点累，不想聊工作，陪我在甲板上坐一会儿吧。",
        "我一直都喜欢无糖茉莉茶，记得下次别给我加糖。",
        "陪我查一下 jasmine tea 的出处。",
        "然后呢？",
        "换个话题，forge？",
    ];
    for s in messages {
        e.fake.push([say("Sure.")]);
        e.agent.send(ch, s, None).await.unwrap();
    }
    for i in 0..3 {
        no_material(&entry(&e, i));
    }
    assert!(entry(&e, 3).contains("served at dawn"));
    assert!(entry(&e, 4).contains("[#unit0]"));
    assert!(!entry(&e, 4).contains("served at dawn"));
    assert!(!entry(&e, 5).contains("[#unit0]"));
}

#[tokio::test]
async fn automatic_passages_are_limited_but_an_explicit_search_can_read_the_rest() {
    let chunks = [
        ("a", "agate sample one"),
        ("b", "agate sample two"),
        ("c", "agate sample three"),
        ("d", "agate sample four"),
        ("e", "agate sample five"),
        ("f", "agate sample six"),
    ];
    for low in [false, true] {
        let e = fixture(json!({}), &chunks, low);
        let ch = e.agent.open_direct(&p("ann")).unwrap();
        e.fake.push([
            call("search", json!({"query": "agate"})),
            call("get_chunk", json!({"id":"unit0"})),
            say("Sure."),
        ]);
        e.agent.send(ch, "agate", None).await.unwrap();
        let initial = entry(&e, 0);
        let more = entry(&e, 1);
        assert_eq!(
            initial.matches("agate sample").count(),
            if low { 2 } else { 3 },
            "{initial}"
        );
        assert!(more.matches("agate sample").count() >= 3, "{more}");
    }
}

#[tokio::test]
async fn adjacent_context_is_included_once_and_only_for_confident_results() {
    for low in [false, true] {
        let chunks = [
            ("scene", "agate sample one"),
            ("scene", "a shared scene between them"),
            ("scene", "agate sample two"),
        ];
        let e = fixture(json!({}), &chunks, low);
        let ch = e.agent.open_direct(&p("ann")).unwrap();
        e.fake.push([say("Sure.")]);
        e.agent.send(ch, "agate", None).await.unwrap();
        let line = entry(&e, 0);
        assert_eq!(line.matches("agate sample").count(), 2);
        assert_eq!(
            line.matches("a shared scene").count(),
            usize::from(!low),
            "{line}"
        );
        assert_eq!(line.contains("Adjacent context only"), !low);
        assert!(line.contains("About ann or their own words"));
    }
}

#[tokio::test]
async fn oversized_utf8_preview_still_allows_a_full_read() {
    let article = format!("agate {} END_MARK", "石".repeat(1800));
    let e = fixture(json!({}), &[("long", &article)], false);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        call("search", json!({"query": "agate"})),
        call("get_chunk", json!({"id":"unit0"})),
        say("Sure."),
    ]);
    e.agent.send(ch, "agate", None).await.unwrap();
    let line = entry(&e, 0);
    let start = line.find("About ann or their own words").unwrap();
    let end = line.find('…').unwrap() + '…'.len_utf8();
    assert!((3997..=4000).contains(&(end - start)));
    assert!(!line.contains("END_MARK"));
    assert!(!agent::request::full_ids(&line).any(|id| id == "unit0"));
    let result: Value = serde_json::from_str(&entry(&e, 1)).unwrap();
    assert_eq!(result["results"][0]["id"], "unit0");
    assert!(!entry(&e, 1).contains("END_MARK"));
    assert!(entry(&e, 2).contains("END_MARK"));
}
