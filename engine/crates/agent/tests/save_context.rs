//! Exercise the actual save/copy/reopen and request assembly paths.
mod common;

use api::endpoints::WireApi;
use common::*;
use std::path::Path;
use world::{Connection, World, message};

const OLD: &str = "PERSONA-SOURCE-9031";
const NEW: &str = "PERSONA-UPDATED-5568";

fn open(path: &Path, persona: &str) -> Env {
    let file = corpus();
    let db = Connection::open(file.path()).unwrap();
    // Change ONLY the persona. The pack version and build fingerprint stay put.
    assert_eq!(
        db.execute(
            "UPDATE prompts SET body=?1 WHERE subject='ann' AND slot='system'",
            [persona]
        )
        .unwrap(),
        1
    );
    drop(db);
    env_in(
        file,
        World::open(path).unwrap(),
        endpoints(WireApi::Chat, true, None),
        retrieve(),
        |_| {},
    )
}

#[tokio::test]
async fn reopening_or_importing_uses_current_persona_even_with_unchanged_manifest() {
    let dir = tempdir::Dir::new();
    let path = dir.0.join("original.sqlite");
    let copy = dir.0.join("copy.sqlite");
    let e = open(&path, OLD);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("ORIGINAL-REPLY")]);
    let first = e.agent.send(ch, "ORIGINAL-USER", None).await.unwrap();
    assert!(e.fake.json()[0].to_string().contains(OLD));
    world::copy_file(&path, &copy, None).unwrap();
    drop(e);

    for file in [&path, &copy] {
        let bytes = std::fs::read(file).unwrap();
        assert!(!bytes.windows(OLD.len()).any(|b| b == OLD.as_bytes()));
        let e = open(file, NEW);
        assert!(segments(&e.agent, ch).is_empty());
        e.clock.advance(60_000);
        e.fake.push([say("SECOND-REPLY")]);
        let second = e.agent.send(ch, "FOLLOWUP", None).await.unwrap();
        let body = e.fake.json()[0].to_string();
        assert!(body.contains(NEW) && !body.contains(OLD));
        for marker in ["ORIGINAL-USER", "ORIGINAL-REPLY", "FOLLOWUP"] {
            assert_eq!(body.matches(marker).count(), 1);
        }
        drop(e);
        let e = open(file, NEW);
        assert_eq!(e.agent.rewind(ch, second).unwrap(), "FOLLOWUP");
        let last = e
            .agent
            .with_world(|w| message::last(w, ch).unwrap().unwrap());
        assert_eq!(last.text, "ORIGINAL-REPLY");
        e.agent.delete_message(ch, first).unwrap();
        e.fake.push([say("NEW-REPLY")]);
        e.agent.send(ch, "AFTER-DELETE", None).await.unwrap();
        let body = e.fake.json()[0].to_string();
        assert!(!body.contains("FOLLOWUP") && !body.contains("ORIGINAL-USER"));
        assert!(body.contains("ORIGINAL-REPLY"));
    }
}

#[tokio::test]
async fn failed_cold_replay_restores_history_and_retry_uses_current_pack() {
    let dir = tempdir::Dir::new();
    let path = dir.0.join("original.sqlite");
    let e = open(&path, OLD);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("WITHDRAWN-ANSWER")]);
    e.agent
        .send(ch, "my first line\nmy second line", None)
        .await
        .unwrap();
    let last = e
        .agent
        .with_world(|w| message::last(w, ch).unwrap().unwrap());
    drop(e);
    let e = open(&path, NEW);
    e.agent.with_world(|w| {
        w.execute_batch(
            r#"
        ALTER TABLE message ADD COLUMN "extra""field" BLOB;
        ALTER TABLE message ADD COLUMN computed TEXT GENERATED ALWAYS AS (author) VIRTUAL;
        UPDATE message SET "extra""field"=x'00abcd' WHERE author='ann';
    "#,
        )
        .unwrap()
    });
    e.fake.push([Reply::Fail("boom".into())]);
    assert!(e.agent.regenerate(ch, last.id).await.is_err());
    assert!(segments(&e.agent, ch).is_empty());
    assert_eq!(
        e.agent
            .with_world(|w| message::last(w, ch).unwrap())
            .as_ref(),
        Some(&last)
    );
    let field = e.agent.with_world(|w| {
        w.query_row(
            r#"SELECT "extra""field" FROM message WHERE id=?1"#,
            [last.id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .unwrap()
    });
    assert_eq!(field, vec![0, 0xab, 0xcd]);
    e.fake.push([say("BETTER-ANSWER")]);
    e.agent.regenerate(ch, last.id).await.unwrap();
    let body = e.fake.json().last().unwrap().to_string();
    assert!(body.contains(NEW) && !body.contains(OLD));
    assert!(!body.contains("WITHDRAWN-ANSWER"));
    assert_eq!(body.matches("my first line").count(), 1);
    assert_eq!(body.matches("my second line").count(), 1);
}

#[tokio::test]
async fn deleting_a_clipped_message_invalidates_every_rendered_copy() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let long = format!("HEAD-MARKER {} TAIL-MARKER", "x".repeat(80_000));
    let first = e.agent.with_world(|w| {
        message::append(w, ch, &world::Actor::User, &long, None, None, T0).unwrap()
    });
    e.fake.push([say("First."), say("Next.")]);
    e.agent.send(ch, "keep this", None).await.unwrap();
    assert!(log_bytes(&e.agent, ch).contains("HEAD-MARKER"));
    e.agent.delete_message(ch, first).unwrap();
    e.agent.send(ch, "continue", None).await.unwrap();
    let body = e.fake.json().last().unwrap().to_string();
    assert!(
        body.contains("keep this")
            && !body.contains("HEAD-MARKER")
            && !body.contains("TAIL-MARKER")
    );
}

#[tokio::test]
async fn a_withdrawn_memory_cannot_return_in_a_summary_after_reopening() {
    use world::{
        Actor, FactKind,
        fact::{self, Audience, NewFact},
    };
    let dir = tempdir::Dir::new();
    let file = dir.0.join("memory.sqlite");
    let e = open(&file, OLD);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let id = e.agent.with_world(|db| {
        let f = NewFact::new(
            Actor::User,
            Audience::Own(p("ann")),
            FactKind::Fact,
            "UNWANTED-MARKER",
        );
        fact::write(db, &f, T0).unwrap().id()
    });
    e.fake.push([say("UNWANTED-MARKER")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    e.agent.with_world(|db| {
        db.execute(
            "INSERT INTO channel_summary(channel,at,text) VALUES (?1,?2,'UNWANTED-MARKER')",
            (ch, T0),
        )
        .unwrap();
        fact::retract(db, id).unwrap();
    });
    drop(e);
    let e = open(&file, NEW);
    e.fake.push([say("Welcome.")]);
    e.agent.send(ch, "continue", None).await.unwrap();
    assert!(!e.fake.json()[0].to_string().contains("UNWANTED-MARKER"));
    assert!(
        e.agent
            .history(ch, None, 10)
            .unwrap()
            .iter()
            .any(|m| m.text == "UNWANTED-MARKER")
    );
}

#[tokio::test]
async fn reopening_an_active_session_can_still_wrap_up_its_messages() {
    let dir = tempdir::Dir::new();
    let file = dir.0.join("close.sqlite");
    let e = open(&file, OLD);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("ORIGINAL-REPLY")]);
    e.agent.send(ch, "ORIGINAL-USER", None).await.unwrap();
    drop(e);
    let e = open(&file, NEW);
    e.fake
        .push([call("wrapup", serde_json::json!({"facts":[]}))]);
    e.agent.wrapup(ch).await.unwrap();
    let request = e.fake.json()[0].to_string();
    assert!(request.contains("ORIGINAL-REPLY") && request.contains("ORIGINAL-USER"));
    assert!(request.contains(NEW) && !request.contains(OLD));
}

#[tokio::test]
async fn another_clients_edit_forces_a_fresh_request_without_flushing_other_channels() {
    let dir = tempdir::Dir::new();
    let path = dir.0.join("shared.sqlite");
    let e = open(&path, OLD);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let other = e.agent.open_direct(&p("bo")).unwrap();
    e.fake.push([say("Hello."), say("Other."), say("Next.")]);
    let first = e.agent.send(ch, "DELETED-WORDS", None).await.unwrap();
    e.agent.send(other, "unrelated", None).await.unwrap();
    let stable = segments(&e.agent, other)[0].id;
    let db = World::open_existing(&path, None).unwrap();
    message::remove(&db, first).unwrap();
    message::append(
        &db,
        ch,
        &world::Actor::User,
        "EXTERNAL-WORDS",
        None,
        None,
        T0 + 2,
    )
    .unwrap();
    e.agent.send(ch, "continue", None).await.unwrap();
    let request = e.fake.json().last().unwrap().to_string();
    assert!(request.contains("EXTERNAL-WORDS") && !request.contains("DELETED-WORDS"));
    assert_eq!(
        e.agent
            .with_world(|w| world::log::current_id(w, other).unwrap()),
        Some(stable)
    );
}
