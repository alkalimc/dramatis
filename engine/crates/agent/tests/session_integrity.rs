//! Verify the actual endpoint requests and persisted public turns, using scripted replies.
mod common;

use api::endpoints::WireApi;
use common::*;
use serde_json::json;
use world::fact::{self, Audience, NewFact};
use world::{Actor, FactKind, channel};

#[tokio::test]
async fn forwarded_words_keep_the_original_author_after_a_roll_and_recent_by_name() {
    let e = env_with(endpoints(WireApi::Chat, true, None), |c| {
        c.agent.roll.k = 10.0
    });
    let ann = e.agent.open_direct(&p("ann")).unwrap();
    let original = e.agent.with_world(|w| {
        world::message::append(
            w,
            ann,
            &Actor::Person(p("ann")),
            "Amber envelope",
            None,
            None,
            T0,
        )
        .unwrap()
    });
    let (bo, posted) = e
        .agent
        .forward(original, &agent::Forward::Person(p("bo")))
        .unwrap();
    e.fake.push([
        say("Noted."),
        call("wrapup", json!({"facts": [], "summary": "A delivery."})),
        say("Yes."),
        call("recent", json!({"person": "bo"})),
        say("Found it."),
    ]);
    e.agent.respond(posted.unwrap()).await.unwrap();
    e.agent.send(bo, "Did you see it?", None).await.unwrap();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.agent
        .send(host, "Read the conversation with Bo.", None)
        .await
        .unwrap();
    let calls = e.fake.json();
    assert_eq!(calls.len(), 5);
    for i in [0, 2, 4] {
        let request = calls[i].to_string().to_lowercase();
        assert!(
            request.contains("forwards you this message")
                && request.contains("ann said:")
                && request.contains("amber envelope"),
            "call {i}: {request}"
        );
    }
}

#[tokio::test]
async fn edits_and_retractions_replace_the_affected_prefix_without_wrapping_stale_facts() {
    let e = env(WireApi::Chat);
    let ann = e.agent.open_direct(&p("ann")).unwrap();
    let id = e.agent.with_world(|w| {
        let f = NewFact::new(
            Actor::User,
            Audience::Own(p("ann")),
            FactKind::Fact,
            "Orchid archive",
        );
        fact::write(w, &f, T0).unwrap().id()
    });
    e.fake.push([say("Hello."), say("Hi."), say("See you.")]);
    e.agent.send(ann, "Good morning", None).await.unwrap();
    let updated = e
        .agent
        .with_world(|w| fact::edit(w, id, "Violet archive", T0 + 1).unwrap());
    e.agent.send(ann, "How are you?", None).await.unwrap();
    e.agent.with_world(|w| fact::retract(w, updated).unwrap());
    e.agent.send(ann, "Bye", None).await.unwrap();
    let calls = e.fake.json();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].to_string().contains("Orchid archive"));
    assert!(calls[1].to_string().contains("Violet archive"));
    assert!(!calls[1].to_string().contains("Orchid archive"));
    assert!(!calls[2].to_string().contains("Violet archive"));
    assert!(!calls[2].to_string().contains("Orchid archive"));
}

#[tokio::test]
async fn a_unique_group_is_not_a_fallback_for_a_wrong_name_or_unknown_member() {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    let e = env_with(ep, |_| {});
    let ann = e.agent.open_direct(&p("ann")).unwrap();
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("Tea"))
        .unwrap();
    for target in ["Unknown", "bo, Missing"] {
        e.fake
            .push([say(&format!("Okay.\\n⇒ say: {target} | Hidden."))]);
        e.agent.send(ann, "Pass this along", None).await.unwrap();
        assert!(e.agent.history(g, None, 5).unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_host_retry_never_announces_a_deleted_memory_or_closed_plan_as_new() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    let remember = call("remember", json!({"text": "Keep tulips"}));
    let promise = call(
        "promise",
        json!({"text": "Buy tulips", "due": "2099-01-01", "person": "ann"}),
    );
    e.fake.push([
        remember.clone(),
        promise.clone(),
        say("Okay."),
        remember,
        promise,
        say("Understood."),
    ]);
    e.agent
        .send(host, "Remember: Keep tulips. Buy tulips tomorrow.", None)
        .await
        .unwrap();
    e.agent.with_world(|w| {
        let facts = fact::all(w, false).unwrap();
        assert_eq!(facts.len(), 2);
        fact::retract(w, facts[0].id).unwrap();
        fact::mark_delivered(w, facts[1].id).unwrap();
    });
    e.agent
        .send(
            host,
            "Try again: remember Keep tulips and buy tulips.",
            None,
        )
        .await
        .unwrap();
    let calls = e.fake.json();
    let last = calls.last().unwrap().to_string();
    assert!(
        last.contains("duplicate_retracted") && last.contains("duplicate_closed"),
        "{last}"
    );
    assert_eq!(
        e.agent.with_world(|w| fact::all(w, false).unwrap().len()),
        1
    );
}

#[tokio::test]
async fn a_person_preview_does_not_suppress_the_first_full_passage() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("find_people", json!({"topic": "forge blade"})),
        say("Bo."),
    ]);
    e.agent.send(host, "Find an expert.", None).await.unwrap();
    let first = e.fake.json();
    let preview = list(&first[1]).last().unwrap().to_string();
    let id = api::cites::ids(&preview)
        .into_iter()
        .next()
        .expect("a preview citation");
    let found: serde_json::Value =
        serde_json::from_str(list(&first[1]).last().unwrap()["content"].as_str().unwrap()).unwrap();
    assert_eq!(found["results"][0]["person_id"], "bo");
    assert_eq!(found["results"][0]["id"], id);
    let get = call("get_chunk", json!({"id": id}));
    e.fake.push([get.clone(), get, say("Read it.")]);
    e.agent.send(host, "Read the source.", None).await.unwrap();
    let calls = e.fake.json();
    let full = list(&calls[3]).last().unwrap()["content"].as_str().unwrap();
    let opened: serde_json::Value = serde_json::from_str(full).unwrap();
    assert_eq!(opened["results"][0]["title"], "forge");
    assert!(opened["results"][0]["text"].is_string());
    let repeat: serde_json::Value =
        serde_json::from_str(list(&calls[4]).last().unwrap()["content"].as_str().unwrap()).unwrap();
    assert_eq!(repeat["results"][0]["in_context"], true);
    assert!(repeat["results"][0].get("text").is_none());
}
