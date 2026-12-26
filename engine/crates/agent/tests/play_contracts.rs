//! End-to-end checks for memory boundaries, trust, promises and message attribution.
//! All conversations use the local fixture corpus and a scripted transport.

mod common;
use api::endpoints::WireApi;
use common::*;
use serde_json::json;
use world::{Actor, FactKind, Mode, bond, channel, fact, message};

fn last_request(e: &Env) -> String {
    e.fake.json().last().expect("a request").to_string()
}

#[tokio::test]
async fn visitor_does_not_inherit_a_whole_direct_chat() {
    let e = env(WireApi::Chat);
    let a = p("ann");
    let b = p("bo");
    let d = e.agent.open_direct(&a).unwrap();
    let write = |s: &str| {
        e.agent.with_world(|w| {
            fact::write(
                w,
                &fact::NewFact::new(
                    Actor::Person(a.clone()),
                    fact::channel_audience(d),
                    FactKind::Fact,
                    s,
                ),
                T0,
            )
            .unwrap()
            .id()
        })
    };
    let before = write("private_before");
    assert!(
        !e.agent
            .with_world(|w| fact::can_see(w, &b, before).unwrap())
    );
    e.fake.push([
        call("request_join", json!({"person":"bo"})),
        say("I'm Bo."),
        say("Hello."),
    ]);
    e.agent
        .send(d, "who knows about blades?", None)
        .await
        .unwrap();
    let after = write("private_after");
    assert!(
        !e.agent
            .with_world(|w| world::session::is_thawed(w, &b).unwrap())
    );
    let bo = e.agent.open_direct(&b).unwrap();
    e.agent.send(bo, "hello", None).await.unwrap();
    let body = last_request(&e);
    let visible =
        [before, after].map(|id| e.agent.with_world(|w| fact::can_see(w, &b, id).unwrap()));
    let sent = ["private_before", "private_after"].map(|s| body.contains(s));
    assert_eq!(
        (visible, sent),
        ([false; 2], [false; 2]),
        "facts visible to guest and sent in guest's own chat"
    );
}

#[tokio::test]
async fn shared_topic_never_moves_private_words_to_group() {
    let e = env(WireApi::Chat);
    let a = p("ann");
    let b = p("bo");
    let d = e.agent.open_direct(&a).unwrap();
    let g = e
        .agent
        .create_group(&[a.clone(), b], Some("jasmine tea"))
        .unwrap();
    e.agent.with_world(|w| {
        bond::set_mode(w, &a, Mode::Enabled).unwrap();
        channel::set_mode(w, g, Mode::Enabled).unwrap();
        message::append(
            w,
            d,
            &Actor::User,
            "jasmine tea PRIVATE_SENTINEL",
            None,
            None,
            T0 - 3600000,
        )
        .unwrap();
    });
    e.fake.push([say("Hi")]);
    for _ in 0..32 {
        if let Some((_, ch)) = e.agent.on_daily().await.unwrap() {
            assert!(
                ch != g || !last_request(&e).contains("PRIVATE_SENTINEL"),
                "private words sent to group model"
            );
            assert!(!log_bytes(&e.agent, g).contains("PRIVATE_SENTINEL"));
            return;
        }
        e.clock.advance(16 * 60000);
    }
    panic!("fixture failed to reach an opening");
}

#[tokio::test]
async fn unshared_host_reads_never_reach_the_next_speaker() {
    let e = env(WireApi::Chat);
    let private = e.agent.open_direct(&p("dee")).unwrap();
    let g = e.agent.create_group(&[p("ann"), p("bo")], None).unwrap();
    e.agent.with_world(|w| {
        channel::add_host(w, g).unwrap();
        message::append(
            w,
            private,
            &Actor::User,
            "PRIVATE_SENTINEL",
            None,
            None,
            T0 - 5000,
        )
        .unwrap();
    });
    e.agent
        .members_changed(g, &[p(api::types::HOST_MEMBER)], &[])
        .await
        .unwrap();
    e.fake.push([
        call("recent", json!({"channel":private.0.to_string()})),
        say("Nothing to report."),
        say("Yes."),
    ]);
    e.agent
        .send(g, "Hostess, are you there?", None)
        .await
        .unwrap();
    e.agent.send(g, "Ann, shall we go?", None).await.unwrap();
    assert!(
        !last_request(&e).contains("PRIVATE_SENTINEL"),
        "host tool response visible to a group member"
    );
}

#[tokio::test]
async fn retracted_fact_disappears_on_the_next_request() {
    let e = env(WireApi::Chat);
    let d = e.agent.open_direct(&p("ann")).unwrap();
    let fid = e.agent.with_world(|w| {
        fact::write(
            w,
            &fact::NewFact::new(
                Actor::User,
                fact::Audience::Own(p("ann")),
                FactKind::Fact,
                "ONLY_IN_FACT",
            ),
            T0,
        )
        .unwrap()
        .id()
    });
    e.fake.push([say("Hi."), say("Bye.")]);
    e.agent.send(d, "hello", None).await.unwrap();
    assert!(last_request(&e).contains("ONLY_IN_FACT"));
    e.agent.with_world(|w| fact::retract(w, fid).unwrap());
    e.agent.send(d, "goodbye", None).await.unwrap();
    assert!(
        !last_request(&e).contains("ONLY_IN_FACT"),
        "retracted fact retained in segment"
    );
}

#[tokio::test]
async fn an_unverified_hurt_cannot_cost_trust() {
    let e = env(WireApi::Chat);
    let a = p("ann");
    let d = e.agent.open_direct(&a).unwrap();
    e.fake.push([
        say("hello"),
        call(
            "wrapup",
            json!({"facts":[],"hurt":{"quote":"Fabricated quote"}}),
        ),
    ]);
    e.agent.send(d, "good morning", None).await.unwrap();
    let trust = || {
        e.agent
            .with_world(|w| bond::user_bond(w, &a).unwrap().trust_exact)
    };
    let before = trust();
    e.agent.wrapup(d).await.unwrap();
    assert_eq!(
        trust(),
        before,
        "a fabricated quote changed the relationship"
    );
}

#[tokio::test]
async fn separate_dates_for_the_same_activity_are_preserved() {
    let e = env(WireApi::Chat);
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    for date in ["2026-03-11", "2026-03-12"] {
        e.fake.push([
            call(
                "promise",
                json!({"text":"call home","due":date,"person":"ann"}),
            ),
            say("ok"),
        ]);
        e.agent
            .send(
                host,
                &format!("set an additional reminder to call home on {date}"),
                None,
            )
            .await
            .unwrap();
    }
    let facts = e.agent.with_world(|w| fact::all(w, false).unwrap());
    let dates: std::collections::BTreeSet<_> = facts
        .into_iter()
        .filter(|f| f.kind == FactKind::Plan)
        .filter_map(|f| f.due)
        .collect();
    assert_eq!(dates.len(), 2, "two distinct dates were requested");
}

#[tokio::test]
async fn forwarded_message_is_not_relabelled_as_user_speech_on_roll() {
    let e = env(WireApi::Chat);
    let d = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([
        say("I took the parcel."),
        say("Noted."),
        call("wrapup", json!({"facts":[],"summary":"A parcel."})),
        call("wrapup", json!({"facts":[],"summary":"A parcel."})),
        say("Yes."),
    ]);
    e.agent.send(d, "hello", None).await.unwrap();
    let m = e.agent.history(d, None, 5).unwrap().pop().unwrap();
    let (ch, post) = e
        .agent
        .forward(
            world::MessageId(m.id.0.parse().unwrap()),
            &agent::Forward::Person(p("bo")),
        )
        .unwrap();
    e.agent.respond(post.unwrap()).await.unwrap();
    assert!(last_request(&e).contains("forwards you"));
    e.agent
        .with_world(|w| world::settings::set_user_name(w, Some("Rhea")).unwrap());
    e.agent.on_rename().await.unwrap();
    e.agent.send(ch, "who said that?", None).await.unwrap();
    let body = last_request(&e);
    assert!(
        !body.contains("Rhea: I took the parcel."),
        "the forwarder became the speaker"
    );
    assert!(body.contains("ann") && body.contains("I took the parcel."));
}
