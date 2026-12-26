//! Pictures the user attaches: how they travel on each wire, how they are shrunk, and what
//! happens when the endpoint will not take them. Over a scripted endpoint.

mod common;

use agent::Error;
use agent::request::Image;
use api::endpoints::{Endpoints, WireApi};
use api::events::{ActivityFailure, ActivityState, TurnActivity};
use common::*;

/// A 1x1 PNG.
fn tiny() -> Image {
    noisy(1)
}

/// A picture that compresses badly, as a PNG, at least `side` pixels wide.
fn noisy(side: u32) -> Image {
    let mut seed = 11u32;
    let img = image::RgbImage::from_fn(side, side, |_, _| {
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        image::Rgb([next(), next(), next()])
    });
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    Image {
        mime: "image/png".into(),
        data_base64: media::base64_encode(&png),
    }
}

fn endpoints_with(model_keys: &str) -> Endpoints {
    Endpoints::from_toml(&format!(
        "[[profile]]\nname = 'p'\nbase_url = 'http://127.0.0.1:9/v1'\nwire_api = 'chat'\n\
         [[profile.model]]\nid = 'model-a'\nforced_tool = true\n{model_keys}\n\
         [roles]\nchat = {{ profile = 'p', model = 'model-a' }}\n"
    ))
    .unwrap()
}

#[tokio::test]
async fn a_picture_goes_out_in_each_protocols_shape() {
    for wire in WIRES {
        let e = env(wire);
        let ch = e.agent.open_direct(&p("ann")).unwrap();
        e.fake.push([say("I see it.")]);
        e.agent
            .send(ch, "what is this?", Some(tiny()))
            .await
            .unwrap();
        let body = String::from_utf8(e.fake.bodies().remove(0)).unwrap();
        let data = tiny().data_base64;
        let sent = match wire {
            WireApi::Chat => format!(r#""image_url":{{"url":"data:image/png;base64,{data}"}}"#),
            WireApi::Responses => format!(r#""image_url":"data:image/png;base64,{data}""#),
            WireApi::Messages => format!(r#""data":"{data}""#),
        };
        assert!(body.contains(&sent), "{wire:?}: {body}");
    }
}

#[tokio::test]
async fn a_large_picture_is_shrunk_under_the_models_cap() {
    let e = env_with(endpoints_with("max_image_bytes = 60000"), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let big = noisy(1200);
    assert!(big.data_base64.len() > 128_000);
    e.fake.push([say("A lot of noise.")]);
    e.agent.send(ch, "this one?", Some(big)).await.unwrap();
    let bodies = e.fake.bodies();
    // The whole request, system text and all, stays under what such an endpoint takes.
    assert!(bodies[0].len() < 128_000, "{}", bodies[0].len());
    assert!(String::from_utf8_lossy(&bodies[0]).contains("data:image/jpeg;base64,"));
}

#[tokio::test]
async fn a_refused_picture_names_its_kind_and_does_not_poison_the_channel() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([Reply::Rejected(
        400,
        "image input needs an account cookie".into(),
    )]);
    let posted = e.agent.post(ch, "what is this?", Some(tiny())).unwrap();
    let err = e.agent.respond(posted).await.unwrap_err();
    assert!(
        matches!(&err, Error::ImageRejected { detail } if detail.contains("account cookie")),
        "{err:?}"
    );
    let failed: Vec<_> = e
        .sink
        .take()
        .into_iter()
        .filter_map(|ev| match ev {
            agent::Event::TurnActivity(TurnActivity { state, .. }) => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed.last(),
        Some(&ActivityState::Failed {
            reason: ActivityFailure::ImageUnsupported
        })
    );

    // The next, text-only message is answered: the stored picture is described, not sent.
    e.fake.push([say("Sure.")]);
    e.agent.send(ch, "never mind, hello", None).await.unwrap();
    let body = String::from_utf8(e.fake.bodies().pop().unwrap()).unwrap();
    assert!(
        !body.contains(&tiny().data_base64) && !body.contains("image_url"),
        "{body}"
    );
    assert!(body.contains("it could not be seen"), "{body}");
}

#[tokio::test]
async fn an_error_without_a_picture_stays_an_ordinary_error() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([Reply::Rejected(400, "bad request".into())]);
    let posted = e.agent.post(ch, "hello", None).unwrap();
    let err = e.agent.respond(posted).await.unwrap_err();
    assert!(matches!(err, Error::Endpoint { .. }), "{err:?}");
}

#[tokio::test]
async fn a_model_marked_blind_is_never_sent_a_picture() {
    let e = env_with(endpoints_with("vision = false"), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("Tell me about it.")]);
    e.agent
        .send(ch, "what is this?", Some(tiny()))
        .await
        .unwrap();
    let body = String::from_utf8(e.fake.bodies().pop().unwrap()).unwrap();
    assert!(
        !body.contains(&tiny().data_base64) && !body.contains("image_url"),
        "{body}"
    );
    assert!(body.contains("it could not be seen"), "{body}");
}

#[tokio::test]
async fn a_sent_picture_is_in_the_message_the_history_and_the_save() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let posted = e.agent.post(ch, "look", Some(tiny())).unwrap();
    let url = format!("data:image/png;base64,{}", tiny().data_base64);

    let announced = e
        .sink
        .take()
        .into_iter()
        .find_map(|ev| match ev {
            agent::Event::MessageAdded(m) => Some(m.message),
            _ => None,
        })
        .unwrap();
    assert_eq!(announced.attachment.map(|a| a.path), Some(url.clone()));

    let shown = e.agent.history(ch, None, 10).unwrap();
    assert_eq!(
        shown[0].attachment.as_ref().map(|a| a.path.clone()),
        Some(url)
    );
    assert!(!shown[0].picture_lost);
    assert_eq!(
        e.agent.with_world(|w| world::picture::usage(w).unwrap().0),
        1
    );

    // Taking the message back takes the picture with it.
    e.agent.rewind(ch, posted.message()).unwrap();
    assert_eq!(
        e.agent.with_world(|w| world::picture::usage(w).unwrap().0),
        0
    );
}

#[tokio::test]
async fn one_picture_sent_twice_is_kept_until_both_messages_are_gone() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let first = e.agent.post(ch, "one", Some(tiny())).unwrap();
    e.clock.advance(60_000);
    let second = e.agent.post(ch, "two", Some(tiny())).unwrap();
    assert_eq!(
        e.agent.with_world(|w| world::picture::usage(w).unwrap().0),
        1
    );
    e.clock.advance(60_000);
    e.agent.rewind(ch, second.message()).unwrap();
    assert_eq!(
        e.agent.with_world(|w| world::picture::usage(w).unwrap().0),
        1
    );
    e.agent.rewind(ch, first.message()).unwrap();
    assert_eq!(
        e.agent.with_world(|w| world::picture::usage(w).unwrap().0),
        0
    );
}

#[tokio::test]
async fn a_forwarded_message_keeps_its_picture_and_the_recipient_sees_it() {
    let e = env(WireApi::Chat);
    let ann = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("I see it.")]);
    e.agent
        .send(ann, "what is this?", Some(tiny()))
        .await
        .unwrap();
    let mine = e.agent.history(ann, None, 5).unwrap().remove(0);
    let id = world::MessageId(mine.id.0.parse().unwrap());

    // To a person: the copy carries the picture and the model gets it.
    let (to, posted) = e
        .agent
        .forward(id, &agent::Forward::Person(p("bo")))
        .unwrap();
    e.fake.push([say("A fine picture.")]);
    e.agent.respond(posted.unwrap()).await.unwrap();
    let copy = e.agent.history(to, None, 5).unwrap().remove(0);
    assert!(copy.attachment.is_some() && copy.forwarded_from == Some(api::types::Author::User));
    let body = String::from_utf8(e.fake.bodies().pop().unwrap()).unwrap();
    assert!(
        body.contains(&tiny().data_base64),
        "the picture reaches the recipient's model"
    );

    // To the favorites: kept with the picture, as the user wrote it.
    let (fav, _) = e.agent.forward(id, &agent::Forward::Favorites).unwrap();
    let kept = e.agent.history(fav, None, 5).unwrap().remove(0);
    assert!(kept.attachment.is_some());
    assert_eq!(kept.author, api::types::Author::User);
}

#[tokio::test]
async fn an_image_only_question_can_be_regenerated_from_the_save() {
    let e = env(WireApi::Chat);
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake.push([say("First look."), say("Second look.")]);
    e.agent.send(ch, "", Some(tiny())).await.unwrap();
    let id = e.agent.with_world(|w| {
        world::log::clear(w).unwrap();
        world::message::last(w, ch).unwrap().unwrap().id
    });
    e.agent.regenerate(ch, id).await.unwrap();
    let sent = e.fake.json().last().unwrap().to_string();
    assert!(sent.contains(&tiny().data_base64) && !sent.contains("First look."));
}

#[test]
fn rejected_images_leave_away_mode_and_history_untouched() {
    let e = env_with(endpoints_with("max_image_bytes = 4"), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.agent.with_world(|w| world::away::begin(w, T0).unwrap());
    for image in [
        Image {
            data_base64: "???".into(),
            ..tiny()
        },
        Image {
            data_base64: "AAAB".into(),
            ..tiny()
        },
        tiny(),
    ] {
        let error = e.agent.post(ch, "", Some(image)).unwrap_err();
        assert!(matches!(error, Error::InvalidImage));
        assert_eq!(
            api::ApiError::from(error),
            api::ApiError::Invalid {
                field: "image".into()
            }
        );
    }
    assert!(e.agent.history(ch, None, 10).unwrap().is_empty());
    e.agent.with_world(|w| {
        assert!(world::away::is_away(w).unwrap());
        assert_eq!(world::picture::usage(w).unwrap(), (0, 0));
    });
}

#[tokio::test]
async fn a_tighter_limit_applies_to_old_images_without_editing_the_save() {
    let e = env_with(endpoints_with(""), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    e.fake
        .push([say("First."), say("Again."), say("Second look.")]);
    e.agent.send(ch, "", Some(tiny())).await.unwrap();
    let picture = e.agent.history(ch, None, 5).unwrap()[0].attachment.clone();
    e.agent
        .set_endpoints(endpoints_with("max_image_bytes = 1"))
        .unwrap();
    e.agent.send(ch, "another look", None).await.unwrap();
    let first = e.agent.with_world(|w| {
        world::log::clear(w).unwrap();
        world::message::last(w, ch).unwrap().unwrap().id
    });
    e.agent.regenerate(ch, first).await.unwrap();
    assert_eq!(
        e.agent.history(ch, None, 10).unwrap()[0].attachment,
        picture
    );
    let bodies = e.fake.bodies();
    assert_eq!(bodies.len(), 3);
    assert!(String::from_utf8_lossy(&bodies[0]).contains(&tiny().data_base64));
    for body in &bodies[1..] {
        let text = String::from_utf8_lossy(body);
        assert!(!text.contains("image_url") && !text.contains(&tiny().data_base64));
    }
    assert!(String::from_utf8_lossy(&bodies[1]).contains("it could not be seen"));
}

#[tokio::test]
async fn changing_roles_between_post_and_reply_rechecks_the_selected_model() {
    let e = env_with(endpoints_with(""), |_| {});
    let ch = e.agent.open_direct(&p("ann")).unwrap();
    let posted = e.agent.post(ch, "look", Some(tiny())).unwrap();
    let mut config = endpoints_with("");
    let mut other = config.profiles[0].models[0].clone();
    other.id = "model-b".into();
    other.max_image_bytes = Some(1);
    config.profiles[0].models.push(other);
    config.roles.as_mut().unwrap().chat.model = "model-b".into();
    e.agent.set_endpoints(config).unwrap();
    e.fake.push([say("Tell me more.")]);
    e.agent.respond(posted).await.unwrap();
    let sent = e.fake.json()[0].clone();
    assert_eq!(sent["model"], "model-b");
    assert!(!sent.to_string().contains("image_url"));
    assert!(sent.to_string().contains("it could not be seen"));
}
