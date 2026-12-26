use super::*;
use world::{Actor, message};

#[tokio::test]
async fn polling_reconciles_reused_ids_even_after_an_announcement_in_this_process() {
    let mut r = rig();
    let e = &mut r.engine;
    e.ports.sink = Arc::new(crate::tracking::Tracking {
        inner: r.events.clone(),
        seen: e.ports.seen.clone(),
    });
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    let writer = world::World::open(e.home.save_path("default")).unwrap();
    e.poll_external().unwrap();
    r.events.take();
    let send = |text| message::append(&writer, wc, &Actor::User, text, None, None, 4).unwrap();
    let old = send("old");
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["old"]);
    message::remove(&writer, old).unwrap();
    assert_eq!(send("replacement"), old);
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["replacement"]);
    message::remove(&writer, old).unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().iter().any(|ev| matches!(ev,
        Event::WorldChanged(w) if w.changes.contains(&WorldChange::Channel { id: ch.clone() })
            && w.changes.contains(&WorldChange::Digest))));
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
}

#[tokio::test]
async fn a_foreign_draft_is_announced_once_after_completion_only() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    let writer = world::World::open(e.home.save_path("default")).unwrap();
    e.poll_external().unwrap();
    r.events.take();
    let draft = message::Draft::start(&writer, wc, &Actor::Person("amy".into()), 8).unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
    draft
        .complete(&writer, "finished", None, None, None)
        .unwrap();
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["finished"]);
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
}
