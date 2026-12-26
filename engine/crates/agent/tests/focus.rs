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
            .post_reply(ch, query, None, quoted.then_some(tea.message()))
            .unwrap();
        e.fake.push([say("Sure.")]);
        e.agent.respond(posted).await.unwrap();
        let line = entry(&e, 0);
        assert_eq!(line.contains("hammered the blade"), forge, "{line}");
        assert_eq!(line.contains("poured the jasmine tea"), !forge, "{line}");
    }
}

fn fixture(wording: Value, chunks: &[(&str, &str)], low: bool) -> Env {
    fixture_window(wording, chunks, low, None)
}

fn fixture_window(wording: Value, chunks: &[(&str, &str)], low: bool, window: Option<u32>) -> Env {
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
        endpoints(WireApi::Chat, true, window),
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

#[tokio::test]
async fn long_ranked_passages_share_space_and_keep_late_matches_readable() {
    let first = format!("FIRST {}\nAnn: copper compass at dusk", "雾".repeat(1900));
    let second = format!("SECOND {}\nBo: copper compass at dawn", "海".repeat(1900));
    let e = fixture(json!({}), &[("a", &first), ("b", &second)], false);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        call("get_chunk", json!({"id":"unit1"})),
        say("Dawn.\n[#unit1]"),
    ]);
    e.agent.send(ch, "copper compass", None).await.unwrap();
    let line = entry(&e, 0);
    for phrase in ["Ann: copper compass at dusk", "Bo: copper compass at dawn"] {
        assert!(line.contains(phrase), "{line}");
    }
    assert!(!line.contains("FIRST") && !line.contains("SECOND"));
    assert_eq!(agent::request::full_ids(&line).count(), 0);
    assert!(entry(&e, 1).contains("SECOND"));
    let reply = e.agent.history(ch, None, 2).unwrap().pop().unwrap();
    assert_eq!(reply.cites.len(), 1);
}

#[tokio::test]
async fn a_personal_followup_changes_subject_and_keeps_the_attribute() {
    let mut b = Builder::new();
    b.person("ann", None)
        .person("bo", None)
        .alias("bo·winter", "bo", "form");
    b.conn()
        .execute(
            "INSERT INTO prompts(subject,slot,body) VALUES ('ann','system','You are ann.')",
            [],
        )
        .unwrap();
    for (id, person, text) in [
        ("first", "bo", "bo birthday May"),
        ("second", "ann", "birthday June"),
        ("noise", "ann", "bo bo bo bo winter winter winter blue"),
    ] {
        b.unit(UnitSpec {
            id,
            template: "profile",
            page: id,
            text,
            persons: &[person],
            ..Default::default()
        });
    }
    let e = env_in(
        b.finish(),
        World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |_| {},
    );
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.agent.post(ch, "bo·winter birthday?", None).unwrap();
    e.fake.push([say("June.")]);
    e.agent
        .send(ch, "ann, What about you?", None)
        .await
        .unwrap();
    let line = entry(&e, 0);
    assert!(
        line.contains("birthday June") && line.contains("What about you?"),
        "{line}"
    );
    assert!(!line.contains("May") && !line.contains("blue"), "{line}");
}

#[tokio::test]
async fn scoped_personal_search_can_fall_back_to_other_accounts() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Steel.")]);
    e.agent
        .send(ch, "Your forge blade steel?", None)
        .await
        .unwrap();
    let line = entry(&e, 0);
    assert!(line.contains("hammered the blade"), "{line}");
}

#[tokio::test]
async fn repeated_excerpts_shrink_to_ids_without_hiding_the_full_source() {
    let article = format!("start {}\nlate agate compass at noon", "石".repeat(2000));
    let e = fixture(json!({}), &[("stone", &article)], false);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("Yes."),
        call("search", json!({"query": "agate compass"})),
        call("get_chunk", json!({"id":"unit0"})),
        say("At noon."),
    ]);
    for _ in 0..2 {
        e.agent.send(ch, "agate compass", None).await.unwrap();
    }
    assert!(entry(&e, 0).contains("at noon"));
    assert!(entry(&e, 1).contains("[#unit0]") && !entry(&e, 1).contains("at noon"));
    assert!(entry(&e, 2).contains("at noon") && !entry(&e, 2).contains("start 石"));
    assert!(entry(&e, 3).contains("start 石"));
    assert_prefix_chain(&e.fake.bodies());
}

#[tokio::test]
async fn transient_guidance_preserves_the_shared_prefix() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake
        .push([say("Hi."), say("Of course."), say("Cooler water.")]);
    for text in ["Hi!", "I'm tired. Sit with me for a bit.", "jasmine tea?"] {
        e.agent.send(ch, text, None).await.unwrap();
    }
    let bodies = e.fake.json();
    let (first, quiet, next) = (list(&bodies[0]), list(&bodies[1]), list(&bodies[2]));
    assert!(quiet.starts_with(first));
    assert!(next.starts_with(&quiet[..quiet.len() - 1]));
    assert!(entry(&e, 1).contains("quiet gesture"));
    assert!(!bodies[2].to_string().contains("quiet gesture"));
    assert!(bodies[1].get("tools").is_none());
}

#[tokio::test]
async fn missing_input_usage_and_undeclared_window_still_roll_and_restore_evidence() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].billing = Some(api::endpoints::Billing::Request);
    let e = env_with(ep, |c| {
        c.agent.roll.fallback_window = 8_000;
    });
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let oversized = format!("Earlier {} final correction", "茶".repeat(7800));
    e.fake.push([
        Reply::Raw(sse(&[
            json!({"choices":[{"index":0,"delta":{"content":oversized},"finish_reason":"stop"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":0,"completion_tokens":1}})
        ],true)),
        call("wrapup", json!({"facts":[], "summary":"Tea needs cooler water."})),
        say("Cooler water."),
    ]);
    for _ in 0..2 {
        e.agent.send(ch, "jasmine tea", None).await.unwrap();
    }
    let logs = segments(&e.agent, ch);
    assert_eq!(logs.len(), 2);
    assert!(e.fake.json()[1].to_string().contains("final correction"));
    let opening = String::from_utf8_lossy(&logs[1].prefix_c);
    assert!(opening.contains("Tea needs cooler water.") && opening.contains("final correction"));
    assert!(opening.len() < 4_000 && opening.contains('…'));
    let first = entry(&e, 0);
    let id = agent::request::full_ids(&first).next().unwrap();
    assert!(agent::request::full_ids(&entry(&e, 2)).any(|next| next == id));
}

#[tokio::test]
async fn the_next_question_can_trigger_roll_before_it_is_sent() {
    let e = env_with(endpoints(WireApi::Chat, true, Some(9_000)), |c| {
        c.agent.roll.k = 1_000_000.0;
    });
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("One."),
        call("wrapup", json!({"facts":[], "summary":"Hello."})),
        say("Two."),
    ]);
    e.agent.send(ch, "Hi!", None).await.unwrap();
    let question = format!("New message {}", "雨".repeat(7000));
    e.agent.send(ch, &question, None).await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 2);
    assert!(!e.fake.json()[1].to_string().contains("New message"));
    assert_eq!(
        e.fake.json()[2].to_string().matches("New message").count(),
        1
    );
}

#[tokio::test]
async fn an_overflowing_summary_falls_back_once_without_leaking_the_instruction() {
    let e = env_with(endpoints(WireApi::Chat, true, Some(200)), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("Saved reply."),
        Reply::Rejected(400, "maximum context length exceeded".into()),
        say("Recovered."),
    ]);
    e.agent.send(ch, "Hi!", None).await.unwrap();
    e.agent.send(ch, "Next question", None).await.unwrap();
    let logs = segments(&e.agent, ch);
    assert_eq!(logs.len(), 2);
    assert!(String::from_utf8_lossy(&logs[1].prefix_c).contains("Saved reply."));
    assert!(
        !e.fake.json()[2]
            .to_string()
            .contains("The conversation is closing")
    );
}

#[tokio::test]
async fn new_terms_can_recover_a_different_excerpt_of_the_same_long_unit() {
    let article = format!("agate at dawn {}\ncopper at sunset", "石".repeat(3000));
    let e = fixture(json!({}), &[("stone", &article)], false);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Early."), say("Late.")]);
    e.agent.send(ch, "agate", None).await.unwrap();
    e.agent.send(ch, "copper", None).await.unwrap();
    assert!(!entry(&e, 0).contains("sunset"));
    assert!(entry(&e, 1).contains("sunset"));
    assert_prefix_chain(&e.fake.bodies());
}

#[tokio::test]
async fn an_oversized_tool_result_fits_and_remains_a_preview() {
    let article = format!("agate at dawn {}\ncopper at sunset", "石".repeat(30_000));
    let e = fixture_window(json!({}), &[("stone", &article)], false, Some(8000));
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        call("get_chunk", json!({"id":"unit0"})),
        call("get_chunk", json!({"id":"unit0"})),
        say("At noon."),
    ]);
    e.agent.send(ch, "agate", None).await.unwrap();
    for i in [1, 2] {
        let last = entry(&e, i);
        let doc: Value = serde_json::from_str(&last).unwrap();
        assert_eq!(doc["results"][0]["truncated"], true);
        assert!(last.contains("dawn") && last.contains("sunset"));
        assert!(e.fake.bodies()[i].len() < 8000 * 3);
    }
}

#[tokio::test]
async fn a_context_rejection_retries_the_live_exchange_once_without_editing_history() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("Saved answer."),
        Reply::Rejected(400, "maximum context length exceeded".into()),
        say("Recovered."),
    ]);
    e.agent.send(ch, "Hi!", None).await.unwrap();
    e.agent.send(ch, "Second question", None).await.unwrap();
    let bodies = e.fake.json();
    assert!(bodies[1].to_string().contains("Saved answer."));
    assert!(!bodies[2].to_string().contains("Saved answer."));
    assert!(entry(&e, 2).contains("Second question"));
    assert!(
        e.agent
            .history(ch, None, 10)
            .unwrap()
            .iter()
            .any(|m| m.text == "Saved answer.")
    );
}

#[tokio::test]
async fn pressure_retry_restores_the_body_behind_a_repeat_reference() {
    let e = fixture(json!({}), &[("tea", "jasmine tea at dawn")], false);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("Yes."),
        Reply::Rejected(400, "maximum context length exceeded".into()),
        call("get_chunk", json!({"id":"unit0"})),
        say("At dawn."),
    ]);
    for _ in 0..2 {
        e.agent.send(ch, "jasmine tea", None).await.unwrap();
    }
    assert!(!entry(&e, 1).contains("at dawn"));
    assert!(
        entry(&e, 2).contains("at dawn"),
        "{:?}",
        (entry(&e, 0), entry(&e, 1), entry(&e, 2))
    );
    assert!(entry(&e, 3).contains("at dawn"));
}

#[tokio::test]
async fn verification_guidance_applies_to_the_reported_claim_only() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Tea."), say("Unknown."), say("Rain.")]);
    for q in [
        "jasmine tea?",
        "I heard the jasmine tea was stolen, can you confirm?",
        "rain today?",
    ] {
        e.agent.send(ch, q, None).await.unwrap();
    }
    for i in 0..3 {
        assert_eq!(entry(&e, i).contains("directly established facts"), i == 1);
    }
    assert_prefix_chain(&e.fake.bodies());
}
