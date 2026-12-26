//! Drive the same full-screen actions over the scripted engine and a buffer
//! backend. No TTY, real save or API keys are needed.
use super::super::{
    session::panel::{Action, Outcome, Panel},
    tui::{
        state::{Mode, State},
        view,
    },
};
use super::*;
use ratatui::{
    Terminal,
    backend::TestBackend,
    crossterm::event::{
        KeyCode as K, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(K::Char(c), KeyModifiers::CONTROL)
}

fn screen(r: &mut Rig) -> State {
    let (names, completions) = r
        .session
        .screen_setup(Box::new(|_| panic!("unexpected password prompt")));
    State::new("demo".into(), names, completions, true)
}

async fn submit(r: &mut Rig, ui: &mut State, action: Action) {
    let outcome = r.session.perform(&action).await;
    ui.finish(
        r.session.panel().await,
        outcome,
        r.out.take(),
        r.session.take_prefill(),
    );
}

fn frame(ui: &mut State, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| view::draw(f, ui)).unwrap();
    let buf = term.backend().buffer();
    buf.content
        .chunks(width.into())
        .map(|line| {
            use unicode_width::UnicodeWidthStr;
            // TestBackend retains the padding cells of wide glyphs.
            let mut text = String::new();
            let mut x = 0;
            while x < line.len() {
                let glyph = line[x].symbol();
                text.push_str(glyph);
                x += glyph.width().max(1);
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn drafts_and_recall_follow_the_channel_but_never_another_save() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    ui.paste("one\r\n二");
    assert_eq!(ui.editor().text, "one\n二");
    assert_eq!(ui.key(K::Enter.into()), None);
    let send = ui.key(ctrl('s')).unwrap();
    assert_eq!(send, Action::Input("one\n二\n".into()));
    submit(&mut r, &mut ui, send).await;
    assert_eq!(ui.panel.history.len(), 1);
    ui.paste("still typing");
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    assert!(ui.editor().text.is_empty());
    ui.paste("private");
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    assert_eq!(ui.editor().text, "still typing");
    ui.key(K::Up.into());
    assert_eq!(ui.editor().text, "one\n二\n");
    ui.key(K::Down.into());
    assert_eq!(ui.editor().text, "still typing");
    submit(&mut r, &mut ui, Action::Input("/logout".into())).await;
    assert!(ui.panel.picking && ui.editor().text.is_empty());
    submit(&mut r, &mut ui, Action::Input("new another".into())).await;
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    ui.key(K::Up.into());
    assert!(ui.editor().text.is_empty());
    assert!(ui.panel.history.is_empty());
}

#[tokio::test]
async fn search_read_back_and_switch_scope_leave_drafts_alone() {
    let mut r = rig().await;
    r.session.set_no_model(true);
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Start(None)).await;
    ui.paste("jasmine");
    let search = ui.key(K::Enter.into()).unwrap();
    assert!(matches!(
        search,
        Action::Search {
            messages: false,
            ..
        }
    ));
    submit(&mut r, &mut ui, search).await;
    assert!(frame(&mut ui, 80, 24).contains("Tea page"));
    let read = ui.key(K::Enter.into()).unwrap();
    submit(&mut r, &mut ui, read).await;
    assert!(ui.result.contains("cooler water"));
    ui.key(K::Esc.into());
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "jasmine");
    ui.key(K::Esc.into());
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    submit(&mut r, &mut ui, Action::Input("important note".into())).await;
    ui.paste("hold");
    ui.key(ctrl('f'));
    ui.key(K::Tab.into());
    ui.paste("important");
    let search = ui.key(K::Enter.into()).unwrap();
    submit(&mut r, &mut ui, search).await;
    let hit = ui.key(K::Enter.into()).unwrap();
    assert!(matches!(hit, Action::Match(..)));
    submit(&mut r, &mut ui, hit).await;
    assert!(ui.result.contains("important note"));
    assert_eq!(ui.editor().text, "hold");
    assert!(r.script.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scripted_replies_become_bubbles_and_hidden_messages_stay_unread() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("(smiles)\nTea time [#u1]"));
    submit(&mut r, &mut ui, Action::Input("hello".into())).await;
    let reply = ui.panel.history.last().unwrap();
    assert!(!reply.own);
    assert!(reply.lines.contains(&(true, "smiles".into())));
    assert!(reply.lines.contains(&(false, "Tea time".into())));
    assert_eq!(unread_of(&r, "ann").await, 0);
    let ann = ui.panel.current.clone().unwrap();
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    {
        let world = world::World::open(Home::new(&r._home.0).world().unwrap()).unwrap();
        world::message::append(
            &world,
            world::ChannelId(ann.0.parse().unwrap()),
            &world::Actor::Person("ann".into()),
            "Come back soon",
            None,
            None,
            9999,
        )
        .unwrap();
    }
    use api::port::Sink;
    let message = r
        .engine
        .history(ann.clone(), None, 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    r.show
        .emit(api::port::Event::MessageAdded(api::events::MessageAdded {
            message,
        }));
    submit(&mut r, &mut ui, Action::Input("/stats".into())).await;
    assert!(!ui.result.contains("Come back soon"));
    assert_eq!(unread_of(&r, "ann").await, 1);
    submit(&mut r, &mut ui, Action::Open(ann)).await;
    assert_eq!(unread_of(&r, "ann").await, 0);
    assert!(frame(&mut ui, 90, 24).contains("Come back soon"));
}

#[tokio::test]
async fn navigation_and_completion_never_answer_a_confirmation() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    ui.paste("/ta");
    ui.key(K::Tab.into());
    assert_eq!(ui.editor().text, "/talk");
    ui.key(ctrl('c'));
    ui.paste("/");
    ui.key(K::Tab.into());
    assert!(ui.suggestions.is_some());
    ui.key(K::Down.into());
    assert_eq!(ui.key(K::Enter.into()), None);
    assert_eq!(ui.editor().text, "/talk");
    let panel = Panel {
        question: Some("Delete?".into()),
        ..Panel::default()
    };
    ui.finish(panel, Outcome::Done, String::new(), None);
    ui.paste("yes");
    ui.key(ctrl('p'));
    ui.key(K::Up.into());
    assert!(ui.menu.is_none() && ui.editor().text.is_empty());
    assert_eq!(ui.key(K::Esc.into()), Some(Action::Input(String::new())));
}

#[tokio::test]
async fn responsive_frames_keep_focus_and_mouse_targets_after_filtering() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    ui.paste("漢字👩‍💻\u{1b}[2J");
    assert!(!ui.editor().text.contains('\u{1b}'));
    for (w, h) in [
        (1, 1),
        (26, 8),
        (28, 9),
        (47, 13),
        (79, 24),
        (80, 24),
        (140, 40),
    ] {
        let text = frame(&mut ui, w, h);
        if w >= 28 {
            assert!(text.contains("漢字"));
        }
        assert_eq!(text.contains("Ctrl B"), w >= 80);
    }
    let roster = ui.key(ctrl('p')).unwrap();
    submit(&mut r, &mut ui, roster).await;
    ui.paste("ann");
    assert_eq!(ui.menu.as_ref().unwrap().mode, Mode::People);
    ui.color = false;
    let text = frame(&mut ui, 50, 15);
    assert!(text.contains("ann") && !text.contains("漢字"));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(ui.mouse(click), Some(Action::Person("ann".into())));
}

#[tokio::test]
async fn history_scroll_uses_the_bottom_and_long_command_results_use_the_top() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    for n in 0..6 {
        submit(&mut r, &mut ui, Action::Input(format!("note {n}"))).await;
    }
    ui.result = "saved".into();
    assert!(frame(&mut ui, 58, 12).contains("note 5"));
    ui.key(K::PageUp.into());
    assert!(ui.offset > 0 && !frame(&mut ui, 58, 12).contains("note 5"));
    ui.result = (0..30).map(|n| format!("row {n}\n")).collect::<String>();
    ui.offset = 0;
    assert!(frame(&mut ui, 58, 12).contains("row 0"));
    ui.key(K::PageDown.into());
    assert!(ui.offset > 0 && !frame(&mut ui, 58, 12).contains("row 0"));
}

#[tokio::test]
async fn recent_messages_use_stable_ids_for_reply_and_favorite() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("The kettle is on."));
    submit(&mut r, &mut ui, Action::Input("hello".into())).await;
    ui.paste("thank you");
    ui.key(ctrl('r'));
    ui.paste("kettle");
    let keep = ui.key(ctrl('s')).unwrap();
    assert!(matches!(keep, Action::Keep(_)));
    submit(&mut r, &mut ui, keep).await;
    assert_eq!(ui.editor().text, "thank you");
    let fav = r.engine.favorites_channel().await.unwrap();
    assert!(
        r.engine.history(fav, None, 1).await.unwrap()[0]
            .text
            .contains("kettle")
    );
    ui.key(ctrl('r'));
    ui.key(K::Enter.into());
    assert!(ui.quote().unwrap().contains("kettle"));
    let reply = ui.key(ctrl('s')).unwrap();
    assert!(matches!(reply, Action::Reply(_, _)));
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("You're welcome."));
    submit(&mut r, &mut ui, reply).await;
    assert!(
        ui.panel
            .history
            .iter()
            .any(|b| b.own && b.context.iter().any(|line| line.contains("kettle")))
    );
    assert!(ui.quote().is_none());
}

#[tokio::test]
async fn starting_with_a_person_respects_an_explicit_library_request() {
    let mut r = rig().await;
    r.session.force_library();
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Start(Some("ann".into()))).await;
    assert!(ui.panel.library && ui.panel.current.is_some());
    ui.paste("jasmine");
    assert!(matches!(
        ui.key(K::Enter.into()),
        Some(Action::Search {
            messages: false,
            ..
        })
    ));
}
