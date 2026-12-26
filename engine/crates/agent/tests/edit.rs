//! Deleting one message and writing the latest reply again.

mod common;

use std::time::Duration;

use api::endpoints::WireApi;
use common::*;
use serde_json::json;
use world::{ChannelId, MessageId, channel, seed, settings};

fn direct(e: &Env, who: &str) -> ChannelId {
    e.agent.open_direct(&p(who)).unwrap()
}

fn id_of(e: &Env, ch: ChannelId, text: &str) -> MessageId {
    let m = e
        .agent
        .history(ch, None, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.text == text)
        .unwrap_or_else(|| panic!("no message {text}"));
    MessageId(m.id.0.parse().unwrap())
}

fn texts(e: &Env, ch: ChannelId) -> Vec<String> {
    e.agent
        .history(ch, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect()
}

fn removed(e: &Env) -> Vec<String> {
    e.sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            agent::Event::MessageRemoved(r) => Some(r.message.0),
            _ => None,
        })
        .collect()
}

fn last_request(e: &Env) -> String {
    String::from_utf8(e.fake.bodies().last().unwrap().clone()).unwrap()
}

#[tokio::test]
async fn a_deleted_reply_is_gone_from_the_chat_and_from_what_the_model_sees_next() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("An unfortunate first line."),
        say("A good second line."),
        say("A third."),
    ]);
    e.agent.send(ch, "first words", None).await.unwrap();
    e.clock.advance(60_000);
    e.agent.send(ch, "second words", None).await.unwrap();
    let bad = id_of(&e, ch, "An unfortunate first line.");
    e.sink.take();

    e.agent.delete_message(ch, bad).unwrap();
    assert_eq!(removed(&e), [bad.0.to_string()]);
    assert_eq!(
        texts(&e, ch),
        ["first words", "second words", "A good second line."]
    );
    let log = log_bytes(&e.agent, ch);
    assert!(!log.contains("unfortunate"), "{log}");
    assert!(log.is_empty());

    e.clock.advance(60_000);
    e.agent.send(ch, "third words", None).await.unwrap();
    let sent = last_request(&e);
    assert!(!sent.contains("unfortunate"));
    assert!(sent.contains("A good second line.") && sent.contains("third words"));
    assert!(sent.contains("first words"));
}

#[tokio::test]
async fn a_deleted_user_message_leaves_its_replies_but_not_its_words() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("Reply one."), say("Reply two.")]);
    e.agent.send(ch, "embarrassing words", None).await.unwrap();
    e.clock.advance(60_000);
    e.agent.send(ch, "fine words", None).await.unwrap();
    let mine = id_of(&e, ch, "embarrassing words");

    e.agent.delete_message(ch, mine).unwrap();
    assert_eq!(texts(&e, ch), ["Reply one.", "fine words", "Reply two."]);
    assert!(!log_bytes(&e.agent, ch).contains("embarrassing"));
    e.fake.push([say("Reply three.")]);
    e.clock.advance(60_000);
    e.agent.send(ch, "more words", None).await.unwrap();
    assert!(!last_request(&e).contains("embarrassing"));
    // A message of no channel, and one of another channel, are refused.
    assert!(e.agent.delete_message(ch, MessageId(99_999)).is_err());
    let other = direct(&e, "bo");
    assert!(e.agent.delete_message(other, mine).is_err());
}

#[tokio::test]
async fn a_message_in_the_opening_block_of_a_later_segment_leaves_that_block() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("The harbor was quiet tonight.")]);
    e.agent.send(ch, "how was the harbor?", None).await.unwrap();
    e.agent
        .with_world(|w| settings::set_user_name(w, Some("Rhea")).unwrap());
    e.fake
        .push([call("wrapup", json!({"facts": [], "summary": "harbor"}))]);
    e.agent.on_rename().await.unwrap();
    let segs = segments(&e.agent, ch);
    assert_eq!(segs.len(), 2);
    let block = |s: &world::log::Segment| String::from_utf8(s.prefix_c.clone()).unwrap();
    assert!(block(&segs[1]).contains("The harbor was quiet tonight."));

    let said = id_of(&e, ch, "The harbor was quiet tonight.");
    e.agent.delete_message(ch, said).unwrap();
    assert!(segments(&e.agent, ch).is_empty());
    e.fake.push([say("More.")]);
    e.agent.send(ch, "continue", None).await.unwrap();
    let sent = last_request(&e);
    assert!(!sent.contains("quiet tonight"));
    assert!(sent.contains("how was the harbor?"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_deleted_while_a_reply_is_being_written() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("Early.")]);
    e.agent.send(ch, "first", None).await.unwrap();
    let early = id_of(&e, ch, "Early.");
    let hold = Hold::new(2);
    e.fake.hold(&hold);
    e.fake.push([say("Late.")]);
    let posted = e.agent.post(ch, "second", None).unwrap();
    let agent = e.agent.clone();
    let running = tokio::spawn(async move { agent.respond(posted).await });
    tokio::time::timeout(Duration::from_secs(20), async {
        while hold.seen() < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        e.agent.delete_message(ch, early),
        Err(agent::Error::Busy)
    ));
    hold.release();
    running.await.unwrap().unwrap();
    assert!(e.agent.delete_message(ch, early).is_ok());
}

#[tokio::test]
async fn the_latest_reply_is_replaced_by_a_new_one_and_the_old_one_leaves_the_model() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("A poor reply."), say("A better reply.")]);
    e.agent.send(ch, "hello there", None).await.unwrap();
    let old = id_of(&e, ch, "A poor reply.");
    e.sink.take();

    e.agent.regenerate(ch, old).await.unwrap();
    assert_eq!(texts(&e, ch), ["hello there", "A better reply."]);
    assert!(removed(&e).contains(&old.0.to_string()));
    let log = log_bytes(&e.agent, ch);
    assert!(!log.contains("poor") && log.contains("A better reply."));
    // The second request asked the same question, without the poor reply.
    let sent = last_request(&e);
    assert!(sent.contains("hello there") && !sent.contains("poor"));
    assert_eq!(e.fake.bodies().len(), 2);
    // Only the latest reply, and nothing of the user's, can be written again.
    assert!(e.agent.regenerate(ch, MessageId(99_999)).await.is_err());
    let mine = id_of(&e, ch, "hello there");
    assert!(e.agent.regenerate(ch, mine).await.is_err());
}

#[tokio::test]
async fn a_failed_try_brings_the_old_reply_back() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake
        .push([say("The first reply."), Reply::Fail("boom".into())]);
    e.agent.send(ch, "hello there", None).await.unwrap();
    let old = id_of(&e, ch, "The first reply.");
    assert!(e.agent.regenerate(ch, old).await.is_err());
    assert_eq!(texts(&e, ch), ["hello there", "The first reply."]);
    assert!(log_bytes(&e.agent, ch).contains("The first reply."));
    // And it can be tried again.
    e.fake.push([say("The second reply.")]);
    let back = id_of(&e, ch, "The first reply.");
    e.agent.regenerate(ch, back).await.unwrap();
    assert_eq!(texts(&e, ch), ["hello there", "The second reply."]);
}

#[tokio::test]
async fn aborting_a_regeneration_restores_the_reply_on_disk_and_log_in_memory() {
    let dir = tempdir::Dir::new();
    let file = dir.0.join("world.db");
    let open = || {
        env_on(
            world::World::open(&file).unwrap(),
            endpoints(WireApi::Chat, true, None),
            retrieve(),
            |_| {},
        )
    };
    let e = open();
    let ch = direct(&e, "ann");
    e.fake.push([say("The first reply.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let old = id_of(&e, ch, "The first reply.");
    let log = log_bytes(&e.agent, ch);
    e.fake.push([Reply::Pending]);
    let started = e.agent.begin_regenerate(ch, old).unwrap();
    let a = e.agent.clone();
    let running = tokio::spawn(async move { a.finish_regenerate(started).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while e.fake.left() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert_eq!(log_bytes(&e.agent, ch), log);
    drop(e);

    let e = open();
    assert_eq!(texts(&e, ch), ["hello", "The first reply."]);
    assert!(log_bytes(&e.agent, ch).is_empty());
    again(&e, ch, "The first reply.", "The second reply.").await;
}

#[tokio::test]
async fn cancelling_after_a_tool_call_discards_the_draft_and_its_log_tail() {
    for reused in [false, true] {
        let e = env(WireApi::Chat);
        let ch = direct(&e, "ann");
        e.fake.push([
            say("First reply."),
            call("search", json!({"query":"harbor"})),
            Reply::Pending,
        ]);
        e.agent.send(ch, "hello", None).await.unwrap();
        let old = id_of(&e, ch, "First reply.");
        let log = log_bytes(&e.agent, ch);
        e.sink.take();
        let mut turn = Box::pin(e.agent.regenerate(ch, old));
        assert!(futures::poll!(&mut turn).is_pending());
        assert_eq!(e.fake.left(), 0);
        assert_eq!(texts(&e, ch), ["hello", ""]);
        assert!(log_bytes(&e.agent, ch).contains("harbor"));
        let other = direct(&e, "bo");
        if reused {
            // A second window removed the draft and posted to a different channel.
            let draft = id_of(&e, ch, "");
            e.agent.with_world(|w| {
                w.execute("DELETE FROM message WHERE id = ?1", [draft])
                    .unwrap();
                let next =
                    world::message::append(w, other, &world::Actor::User, "keep", None, None, T0)
                        .unwrap();
                assert_eq!(next, draft);
            });
        }
        drop(turn);
        if reused {
            assert_eq!(texts(&e, other), ["keep"]);
        }
        assert_eq!(texts(&e, ch), ["hello", "First reply."]);
        assert_eq!(log_bytes(&e.agent, ch), log);
        assert_eq!(removed(&e).len(), if reused { 1 } else { 2 });
    }
}

#[tokio::test]
async fn restoring_history_does_not_require_permission_to_send_a_new_message() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("Already read.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let old = id_of(&e, ch, "Already read.");
    e.agent
        .with_world(|w| channel::mark_read(w, ch, old).unwrap());
    let started = e.agent.begin_regenerate(ch, old).unwrap();
    // Settings can change while the replacement is in flight.
    e.agent.with_world(|w| {
        world::bond::set_mode(w, &p("ann"), world::Mode::Disabled).unwrap();
        channel::set_archived(w, ch, true).unwrap();
    });
    drop(started);
    e.agent.with_world(|w| {
        let last = world::message::last(w, ch).unwrap().unwrap();
        assert_eq!(last.text, "Already read.");
        let c = channel::get(w, ch).unwrap();
        assert!(c.archived);
        assert_eq!(c.read_up_to, Some(last.id));
    });
}

#[tokio::test]
async fn a_regeneration_cannot_finish_against_a_different_save() {
    let a = env(WireApi::Chat);
    let b = env(WireApi::Chat);
    let ch = direct(&a, "ann");
    assert_eq!(ch, direct(&b, "ann"));
    a.fake.push([say("Reply A.")]);
    b.fake.push([say("Reply B.")]);
    a.agent.send(ch, "one", None).await.unwrap();
    b.agent.send(ch, "two", None).await.unwrap();
    let started = a
        .agent
        .begin_regenerate(ch, id_of(&a, ch, "Reply A."))
        .unwrap();
    assert!(b.agent.finish_regenerate(started).await.is_err());
    assert_eq!(texts(&a, ch), ["one", "Reply A."]);
    assert_eq!(texts(&b, ch), ["two", "Reply B."]);
}

#[tokio::test]
async fn dropping_an_unpolled_regeneration_restores_its_opening_and_releases_the_channel() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([say("The opening.")]);
    e.agent.send(ch, "hello", None).await.unwrap();
    let old = id_of(&e, ch, "The opening.");
    let opening = seed::Opening {
        person: p("ann"),
        channel: ch,
        kind: seed::SeedKind::Birthday(2026),
        material: vec![],
        fact: None,
    };
    let seeds = e.agent.with_world(|w| {
        seed::delivered(w, &opening, old, T0).unwrap();
        seed::for_message(w, old).unwrap()
    });
    assert_eq!(seeds.len(), 1);
    e.agent.with_world(|w| world::log::clear(w).unwrap());
    e.sink.take();
    let started = e.agent.begin_regenerate(ch, old).unwrap();
    assert_eq!(texts(&e, ch), ["hello"]);
    drop(e.agent.finish_regenerate(started));
    let back = id_of(&e, ch, "The opening.");
    assert_eq!(
        e.agent.with_world(|w| seed::for_message(w, back).unwrap()),
        seeds
    );
    assert!(matches!(
        e.sink.take().as_slice(),
        [
            agent::Event::MessageRemoved(_),
            agent::Event::MessageAdded(_)
        ]
    ));
    again(&e, ch, "The opening.", "New opening.").await;
    let new = id_of(&e, ch, "New opening.");
    assert_eq!(
        e.agent.with_world(|w| seed::for_message(w, new).unwrap()),
        seeds
    );
}

/// The owner's setup: chat on a model whose tools are emulated in text.
fn emulated() -> Env {
    let mut ep = endpoints(WireApi::Chat, true, None);
    ep.profiles[0].models[0].native_tools = Some(false);
    env_with(ep, |_| {})
}

const WRAPUP_DOC: &str = r#"{"facts":[],"hurt":{},"summary":""}"#;

async fn again(e: &Env, ch: ChannelId, text: &str, next: &str) {
    let old = id_of(e, ch, text);
    e.fake.push([say(next)]);
    e.agent
        .regenerate(ch, old)
        .await
        .unwrap_or_else(|err| panic!("regenerating {text:?}: {err:?}"));
    assert_eq!(texts(e, ch).last().unwrap(), next);
}

#[tokio::test]
async fn a_reply_on_emulated_tools_is_written_again() {
    let e = emulated();
    let ch = direct(&e, "ann");
    e.fake.push([say("First try.")]);
    e.agent.send(ch, "hello there", None).await.unwrap();
    again(&e, ch, "First try.", "Second try.").await;
    again(&e, ch, "Second try.", "Third try.").await;
}

#[tokio::test]
async fn a_reply_is_written_again_after_the_conversation_was_wrapped_up() {
    for emulated in [false, true] {
        let mut ep = endpoints(WireApi::Chat, true, None);
        if emulated {
            ep.profiles[0].models[0].native_tools = Some(false);
        }
        let e = env_with(ep, |_| {});
        let ch = direct(&e, "ann");
        e.fake.push([say("First try."), say(WRAPUP_DOC)]);
        e.agent.send(ch, "hello there", None).await.unwrap();
        if emulated {
            e.agent.wrapup(ch).await.unwrap();
        } else {
            e.fake
                .push([call("wrapup", json!({"facts": [], "summary": ""}))]);
            e.agent.wrapup(ch).await.unwrap();
        }
        again(&e, ch, "First try.", "Second try.").await;
        let sent = last_request(&e);
        assert!(
            sent.contains("hello there") && !sent.contains("First try."),
            "{sent}"
        );
    }
}

#[tokio::test]
async fn a_reply_is_written_again_after_a_resend_and_after_a_delete() {
    let e = emulated();
    let ch = direct(&e, "ann");
    e.fake.push([say("One."), say("Two.")]);
    e.agent.send(ch, "first", None).await.unwrap();
    e.agent.send(ch, "second", None).await.unwrap();
    // Delete the earlier reply; the latest one can still be written again.
    let one = id_of(&e, ch, "One.");
    e.agent.delete_message(ch, one).unwrap();
    again(&e, ch, "Two.", "Two again.").await;
    // Take the user's last words back and send them anew.
    let second = id_of(&e, ch, "second");
    let words = e.agent.rewind(ch, second).unwrap();
    e.fake.push([say("Fresh.")]);
    e.agent.send(ch, &words, None).await.unwrap();
    again(&e, ch, "Fresh.", "Fresh again.").await;
}

#[tokio::test]
async fn a_group_reply_is_written_again() {
    let e = emulated();
    let g = e
        .agent
        .create_group(&[p("ann"), p("bo")], Some("smithing"))
        .unwrap();
    e.fake.push([say("Bo: steel from the north.")]);
    e.agent
        .send(g, "where does the steel come from?", None)
        .await
        .unwrap();
    let first = e.agent.history(g, None, 5).unwrap().pop().unwrap().text;
    again(&e, g, &first, "from the east.").await;
}

#[tokio::test]
async fn the_hosts_reply_is_written_again_also_after_a_tool_call() {
    let e = emulated();
    let host = e.agent.with_world(|w| channel::host(w).unwrap());
    e.fake.push([
        call(
            "set_mode",
            json!({"target_kind": "person", "target": "ann", "mode": "enabled"}),
        ),
        say("Ann is enabled."),
    ]);
    e.agent.send(host, "please enable ann", None).await.unwrap();
    again(&e, host, "Ann is enabled.", "Done, Ann is enabled.").await;
}

#[tokio::test]
async fn a_wrapup_an_older_version_left_in_the_log_is_not_taken_for_the_question() {
    for emulated in [false, true] {
        let mut ep = endpoints(WireApi::Chat, true, None);
        if emulated {
            ep.profiles[0].models[0].native_tools = Some(false);
        }
        let e = env_with(ep, |_| {});
        let ch = direct(&e, "ann");
        e.fake.push([say("First try.")]);
        e.agent.send(ch, "hello there", None).await.unwrap();
        // What a build without the cut-off left at the end of the segment.
        e.agent.with_world(|w| {
            let seg = world::log::current(w, ch).unwrap().unwrap().id;
            let put = |role, json: serde_json::Value| {
                world::log::append(w, seg, role, json.to_string().as_bytes(), T0).unwrap();
            };
            put(
                world::log::Role::User,
                json!({"role": "user", "parts": [{"part": "text", "text":
                    "The conversation is closing. Step out of the scene and do not answer as the character. Give only the wrap-up."}]}),
            );
            put(
                world::log::Role::Assistant,
                json!({"role": "assistant", "parts": [{"part": "text", "text": WRAPUP_DOC}]}),
            );
        });
        again(&e, ch, "First try.", "Second try.").await;
        let sent = last_request(&e);
        assert!(
            sent.contains("hello there") && !sent.contains("First try."),
            "{sent}"
        );
        assert!(!sent.contains("The conversation is closing"), "{sent}");
    }
}

#[tokio::test]
async fn a_reply_is_written_again_after_the_log_rolled_over() {
    let e = emulated();
    let ch = direct(&e, "ann");
    e.fake.push([say("First try.")]);
    e.agent.send(ch, "hello there", None).await.unwrap();
    e.agent
        .with_world(|w| settings::set_user_name(w, Some("Rhea")).unwrap());
    e.fake
        .push([say(r#"{"facts":[],"hurt":{},"summary":"tea"}"#)]);
    e.agent.on_rename().await.unwrap();
    assert_eq!(segments(&e.agent, ch).len(), 2);
    let block = segments(&e.agent, ch)[1].prefix_c.clone();
    let old = id_of(&e, ch, "First try.");
    drop(e.agent.begin_regenerate(ch, old).unwrap());
    assert_eq!(segments(&e.agent, ch)[1].prefix_c, block);
    // A failed try leaves the block and the reply as they were.
    let old = id_of(&e, ch, "First try.");
    e.fake.push([Reply::Fail("boom".into())]);
    assert!(e.agent.regenerate(ch, old).await.is_err());
    assert_eq!(texts(&e, ch), ["hello there", "First try."]);
    assert_eq!(segments(&e.agent, ch)[1].prefix_c, block);
    let kept = e.agent.with_world(|w| {
        let seg = world::log::current(w, ch).unwrap().unwrap().id;
        world::log::entries(w, seg).unwrap().len()
    });
    assert_eq!(kept, 0);
    again(&e, ch, "First try.", "Second try.").await;
    let sent = last_request(&e);
    assert!(
        sent.contains("hello there") && !sent.contains("First try."),
        "{sent}"
    );
}

#[tokio::test]
async fn the_original_speaker_and_date_stay_clear_on_regeneration_and_on_a_new_topic() {
    let e = env(WireApi::Chat);
    let ch = direct(&e, "ann");
    e.fake.push([
        say("I'll pick."),
        say("I'll choose."),
        say("Tea."),
        say("Source."),
    ]);
    e.agent
        .send(ch, "Let's meet here tomorrow. You pick the book.", None)
        .await
        .unwrap();
    let old = id_of(&e, ch, "I'll pick.");
    e.agent.regenerate(ch, old).await.unwrap();
    for req in e.fake.json() {
        let text = req.to_string();
        assert!(
            text.contains("Doc is asking you, ann, to handle")
                && text.contains("tomorrow is 2026-03-11 Wednesday"),
            "{text}"
        );
        assert!(req["tools"].as_array().is_none_or(Vec::is_empty));
    }
    let log = log_bytes(&e.agent, ch);
    assert!(
        log.contains("tomorrow is 2026-03-11 Wednesday")
            && !log.contains("Doc is asking you, ann, to handle")
    );
    e.agent
        .send(ch, "I prefer jasmine tea without sugar.", None)
        .await
        .unwrap();
    let text = last_request(&e);
    assert!(
        text.contains("Doc is describing their own preference")
            && !text.contains("Doc is asking you, ann, to handle")
    );
    e.agent
        .send(
            ch,
            "I like teas. Please check the source for jasmine tea.",
            None,
        )
        .await
        .unwrap();
    assert!(
        e.fake.json()[3]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );
    assert!(!last_request(&e).contains("Doc is describing their own preference"));

    e.fake.push([say("All yours."), say("Deal.")]);
    e.agent
        .send(ch, "Let's meet here tomorrow. I'll pick the book.", None)
        .await
        .unwrap();
    assert!(last_request(&e).contains("Doc is volunteering to do this"));
    e.agent
        .send(
            ch,
            "Let's meet here tomorrow. I'll pick, you bring tea.",
            None,
        )
        .await
        .unwrap();
    assert!(last_request(&e).contains("Doc is speaking to ann."));
}

#[tokio::test]
async fn cancelling_an_ordinary_turn_discards_only_its_own_draft() {
    for replaced in [false, true] {
        let e = env(WireApi::Chat);
        let ch = direct(&e, "ann");
        e.fake
            .push([call("search", json!({"query":"harbor"})), Reply::Pending]);
        let mut task = Box::pin(e.agent.send(ch, "hello", None));
        assert!(futures::poll!(&mut task).is_pending());
        let id = id_of(&e, ch, "");
        if replaced {
            e.agent.with_world(|w| {
                world::message::remove(w, id).unwrap();
                let current = world::message::append(
                    w,
                    ch,
                    &world::Actor::Person(p("ann")),
                    "keep",
                    None,
                    None,
                    T0,
                )
                .unwrap();
                assert_eq!(id, current);
            });
        }
        drop(task);
        if replaced {
            assert_eq!(texts(&e, ch), ["hello", "keep"]);
        } else {
            assert_eq!(texts(&e, ch), ["hello"]);
        }
    }
}
