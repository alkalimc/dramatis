//! A corpus of only the required parts (units and their lexical index): the host still
//! talks and uses the tools that read the corpus, and nobody is offered to talk to.

mod common;

use api::endpoints::WireApi;
use common::*;
use folio::fixture::{Builder, UnitSpec};
use serde_json::json;
use world::channel;

fn bare() -> Env {
    let mut b = Builder::minimal();
    for (id, text) in [
        ("m1", "The lantern burns at the harbour"),
        ("m2", "Boats return before the tide"),
    ] {
        b.unit(UnitSpec {
            id,
            template: "note",
            page: "Harbour",
            text,
            ..UnitSpec::default()
        });
    }
    env_in(
        b.finish(),
        world::World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |_| {},
    )
}

fn said(e: &Env, ch: world::ChannelId) -> Vec<String> {
    e.agent
        .history(ch, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect()
}

#[tokio::test]
async fn the_host_talks_with_the_neutral_defaults_and_searches_the_corpus() {
    let e = bare();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("search", json!({"query": "lantern"})),
        say("The lantern burns at the harbour."),
    ]);
    e.agent
        .send(host, "where is the lantern?", None)
        .await
        .unwrap();
    assert!(said(&e, host).contains(&"The lantern burns at the harbour.".to_owned()));

    // The host's session carries the built-in wording, since the corpus has none.
    let first = String::from_utf8_lossy(&e.fake.bodies()[0]).into_owned();
    assert!(first.contains("Host"), "{first}");
    // The search result reached the model.
    let second = String::from_utf8_lossy(&e.fake.bodies()[1]).into_owned();
    assert!(second.contains("harbour"), "{second}");
}

#[tokio::test]
async fn people_tools_find_nobody_and_never_fail() {
    let e = bare();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call("find_people", json!({"topic": "lantern"})),
        call("birthdays", json!({})),
        say("Nobody to suggest."),
    ]);
    e.agent
        .send(host, "who knows the lantern?", None)
        .await
        .unwrap();
    assert!(said(&e, host).contains(&"Nobody to suggest.".to_owned()));
    assert_eq!(e.fake.bodies().len(), 3);

    assert!(!e.agent.has_persona("ann"));
    assert!(e.agent.open_direct(&p("ann")).is_err());
    // The first-run host turns and the idle ones have nobody to open with.
    e.agent.presence(true).await.unwrap();
    assert!(e.agent.on_event().await.unwrap().is_none());
    assert!(e.agent.on_daily().await.unwrap().is_none());
}

#[tokio::test]
async fn a_person_needs_only_a_system_prompt_to_be_spoken_to() {
    let mut b = Builder::minimal();
    b.unit(UnitSpec {
        id: "m1",
        template: "note",
        page: "Harbour",
        text: "Ann tends the lantern at the harbour",
        ..UnitSpec::default()
    });
    b.conn()
        .execute_batch(
            "CREATE TABLE persons (person_id TEXT PRIMARY KEY);
             INSERT INTO persons VALUES ('ann'), ('bo');
             CREATE TABLE prompts (subject TEXT, slot TEXT, body TEXT);
             INSERT INTO prompts VALUES ('ann', 'system', 'You are Ann.'),
                                        ('bo', 'tone', 'Bo speaks briefly.');",
        )
        .unwrap();
    let e = env_in(
        b.finish(),
        world::World::in_memory().unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |_| {},
    );
    assert!(e.agent.has_persona("ann") && !e.agent.has_persona("bo"));
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Good evening.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    assert!(said(&e, ch).contains(&"Good evening.".to_owned()));
    let body = String::from_utf8_lossy(&e.fake.bodies()[0]).into_owned();
    assert!(body.contains("You are Ann."), "{body}");
}
