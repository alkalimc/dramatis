//! The session end to end over a scripted endpoint: no network, no real key.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};

use api::Api;
use application::Engine;
use application::home::Home;
use async_trait::async_trait;
use folio::fixture::{Builder, TempFolio, UnitSpec};
use futures::StreamExt;
use llm::Transport;
use llm::transport::{HttpRequest, HttpResponse, StreamResponse};
use runtime::{Options, Runtime};
use serde_json::json;

use super::command::{Command, parse};
use super::interrupt::Interrupt;
use super::render::{Marker, Style};
use super::session::Session;
use super::show::{Names, Show, Term};

enum Reply {
    Say(&'static str),
    /// A tool call with its JSON arguments.
    Tool(&'static str, serde_json::Value),
    Fail(&'static str),
    /// The endpoint never answers.
    Hang,
}

/// Answers chat-completion streams from a script, cutting each text in two deltas.
#[derive(Default)]
struct Scripted(Mutex<VecDeque<Reply>>, Mutex<Vec<String>>);

fn sse(events: &[serde_json::Value]) -> String {
    let mut s: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    s.push_str("data: [DONE]\n\n");
    s
}

#[async_trait]
impl Transport for Scripted {
    /// Chat only streams; the one plain request is the update check, answered with a
    /// release newer than any build.
    async fn send(&self, req: HttpRequest) -> llm::Result<HttpResponse> {
        if req.url.ends_with("/chat/completions") {
            let payload: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert!(payload.get("tools").is_none_or(|v| v == &json!([])));
            let text = payload["messages"].to_string();
            self.1.lock().unwrap().push(text.clone());
            assert!(
                text.contains("Read one line")
                    && text.contains("Stage cue")
                    && !text.contains("Unrelated private input")
            );
            return Ok(HttpResponse{status:200,body:json!({"choices":[{"index":0,"message":{"role":"assistant","content":"Isolated response"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":5}}).to_string().into_bytes(),retry_after:None});
        }
        assert_eq!(req.url, application::update::LATEST_URL);
        Ok(HttpResponse {
            status: 200,
            body: br#"{"tag_name":"v99.0.0","html_url":"https://github.com/alkalimc/sermo-chat/releases/tag/v99.0.0"}"#.to_vec(),
            retry_after: None,
        })
    }

    async fn open(&self, req: HttpRequest) -> llm::Result<StreamResponse> {
        let payload: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        self.1.lock().unwrap().push(payload["messages"].to_string());
        let reply = self.0.lock().unwrap().pop_front().expect("script ran out");
        let body = match reply {
            Reply::Say(text) => {
                let mid = text.char_indices().nth(text.chars().count() / 2).unwrap().0;
                let delta = |t: &str| json!({"choices": [{"index": 0, "delta": {"content": t}}]});
                sse(&[
                    delta(&text[..mid]),
                    delta(&text[mid..]),
                    json!({"choices": [], "usage": {"prompt_tokens": 40,
                        "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 8}}}),
                ])
            }
            Reply::Tool(name, args) => {
                let chunk = |d: serde_json::Value| json!({"choices": [{"index": 0, "delta": d}]});
                sse(&[
                    chunk(json!({"tool_calls": [{"index": 0, "id": "call_1",
                        "function": {"name": name, "arguments": ""}}]})),
                    chunk(json!({"tool_calls": [{"index": 0,
                        "function": {"arguments": args.to_string()}}]})),
                    json!({"choices": [], "usage": {"prompt_tokens": 40, "completion_tokens": 7}}),
                ])
            }
            Reply::Fail(message) => sse(&[json!({"error": {"message": message}})]),
            Reply::Hang => std::future::pending().await,
        };
        Ok(StreamResponse {
            status: 200,
            chunks: futures::stream::iter(vec![Ok(body.into_bytes())]).boxed(),
            retry_after: None,
        })
    }
}

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Buf {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

const WORDING: &str = r#"{"user.you": "Doc", "host.name": "Hostess"}"#;

fn corpus(wording: &str, host: bool) -> TempFolio {
    let mut b = Builder::new()
        .manifest("user_placeholder", r#""<U>""#)
        .manifest("wording", wording)
        .manifest("scene_marker", r#"["(", ")"]"#)
        .manifest(
            "credits",
            r#"{"by":"Someone","url":"https://example.org/me","project":"https://example.org/corpus",
                "licence":"CC BY-NC-SA 4.0"}"#,
        );
    b.person("ann", None).person("bo", None).person("cy", None);
    b.alias("Annie", "ann", "term_exact");
    b.alias("Lady A", "ann", "redirect");
    b.alias("Lady B", "bo", "redirect");
    for (id, page, text, persons) in [
        (
            "u1",
            "Tea page",
            "Ann said the jasmine tea needs cooler water",
            &["ann"][..],
        ),
        (
            "u2",
            "Forge page",
            "Bo hammered the blade at the forge until dawn",
            &["bo"][..],
        ),
    ] {
        b.unit(UnitSpec {
            id,
            template: "dialogue",
            page,
            header: page,
            text,
            persons,
            span: None,
        });
    }
    for subject in ["ann", "cy"] {
        for (slot, body) in [
            ("system", "You are a person."),
            ("tone", "Brief."),
            ("capability", "Knows tea."),
        ] {
            b.conn()
                .execute(
                    "INSERT INTO prompts(subject, slot, body) VALUES (?1, ?2, ?3)",
                    [subject, slot, body],
                )
                .unwrap();
        }
    }
    if host {
        b.conn()
            .execute(
                "INSERT INTO prompts(subject, slot, body) VALUES ('host', 'in_world', 'You run the desk.')",
                [],
            )
            .unwrap();
    }
    b.finish()
}

/// A throwaway home directory.
struct TempHome(std::path::PathBuf);

impl TempHome {
    fn new() -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sermo-chat-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Rig {
    session: Session,
    completions: super::complete::Completions,
    show: Arc<Show>,
    engine: Arc<Engine>,
    names: Arc<Names>,
    bridge: Arc<runtime::AgentBridge>,
    interrupt: Arc<Interrupt>,
    out: Buf,
    script: Arc<Scripted>,
    _home: TempHome,
    _folio: TempFolio,
}

async fn rig() -> Rig {
    rig_wording(WORDING).await
}

async fn rig_wording(wording: &str) -> Rig {
    rig_with(wording, false).await
}

async fn rig_with(wording: &str, host: bool) -> Rig {
    rig_full(wording, host, true, None).await
}

/// `with_save: false` is a home where the user has not picked a save yet.
async fn rig_full(wording: &str, host: bool, with_save: bool, recorded: Option<&str>) -> Rig {
    rig_setup(wording, host, with_save, recorded, true).await
}

/// `endpoints: false` is a home with no endpoints file: library mode from the start.
async fn rig_setup(
    wording: &str,
    host: bool,
    with_save: bool,
    recorded: Option<&str>,
    endpoints: bool,
) -> Rig {
    rig_over(corpus(wording, host), with_save, recorded, endpoints).await
}

/// The same over a corpus of the caller's.
async fn rig_over(
    folio: TempFolio,
    with_save: bool,
    recorded: Option<&str>,
    endpoints: bool,
) -> Rig {
    rig_at(TempHome::new(), folio, with_save, recorded, endpoints).await
}

async fn rig_at(
    home: TempHome,
    folio: TempFolio,
    with_save: bool,
    recorded: Option<&str>,
    endpoints: bool,
) -> Rig {
    if endpoints {
        std::fs::write(
            home.0.join("endpoints.toml"),
            "[[profile]]\nname = 'p'\nbase_url = 'http://127.0.0.1:9/v1'\nwire_api = 'chat'\n\
             [[profile.model]]\nid = 'model-a'\n\
             [roles]\nchat = { profile = 'p', model = 'model-a' }\n",
        )
        .unwrap();
    }
    if with_save {
        // A save to open, as a first run leaves the home after the user picks one.
        let h = Home::new(&home.0);
        h.create().unwrap();
        drop(world::World::open(h.save_path("default")).unwrap());
    }
    if let Some(name) = recorded {
        let h = Home::new(&home.0);
        h.create().unwrap();
        h.set_current_save(name).unwrap();
    }
    let out = Buf::default();
    let term = Arc::new(Term::new(Box::new(out.clone()), Style::PLAIN));
    let show = Arc::new(Show::new(term.clone()));
    let script = Arc::new(Scripted::default());
    let services = runtime::Services::isolated(script.clone());
    if endpoints {
        services.keys.set("p", "sk-test").unwrap();
    }
    let runtime = Runtime::open(
        Home::new(&home.0),
        Some(folio.path().to_owned()),
        show.clone(),
        Options {
            services: Some(services),
            quiet: true,
            frontend: runtime::Frontend::Terminal,
            password: None,
            restart: None,
            choose_file: None,
            choose_folder: None,
            open_url: None,
        },
    )
    .unwrap();
    let engine = runtime.engine;
    let names = Arc::new(Names::load(&engine).await.unwrap());
    let scene = engine.wording().await.unwrap().scene_marker;
    show.bind(names.clone(), Marker::new(&(scene.open, scene.close)));
    let bridge = runtime.bridge.unwrap();
    let completions = super::complete::Completions::default();
    let interrupt = Arc::new(Interrupt::default());
    Rig {
        session: Session::new(
            engine.clone(),
            bridge.clone(),
            term,
            show.clone(),
            names.clone(),
            completions.clone(),
            interrupt.clone(),
        )
        .await,
        completions,
        show,
        engine,
        names,
        bridge,
        interrupt,
        out,
        script,
        _home: home,
        _folio: folio,
    }
}

impl Rig {
    async fn run(&mut self, line: &str) -> String {
        self.session.input(line).await;
        self.out.take()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_cancels_a_hung_turn_and_the_session_goes_on() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script.0.lock().unwrap().push_back(Reply::Hang);
    let interrupt = r.interrupt.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        interrupt.hit();
    });
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), r.run("hello?"))
        .await
        .expect("Ctrl-C ends the wait");
    assert!(out.contains("cancelled"), "{out}");
    r.script.0.lock().unwrap().push_back(Reply::Say("Back."));
    assert!(r.run("again").await.contains("Back."));
}

#[tokio::test]
async fn ctrl_c_during_regeneration_restores_history_before_the_next_command() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script
        .0
        .lock()
        .unwrap()
        .extend([Reply::Say("First answer."), Reply::Hang]);
    r.run("how is the tea?").await;
    let interrupt = r.interrupt.clone();
    let script = r.script.clone();
    let cancel = async move {
        // Deliver the interrupt only once the replacement request is in flight.
        while !script.0.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        interrupt.hit();
    };
    let (out, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(r.run("/regen"), cancel)
    })
    .await
    .expect("Ctrl-C ends regeneration");
    assert!(out.contains("cancelled"), "{out}");
    let history = r.run("/history 10").await;
    assert!(history.contains("First answer."), "{history}");
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Second answer."));
    assert!(r.run("/regen").await.contains("Second answer."));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_streamed_reply_is_rendered_and_the_session_survives_a_failure() {
    let mut r = rig().await;
    let listed = r.run("/list").await;
    assert!(
        listed.contains("ann") && !listed.contains("bo "),
        "{listed}"
    );
    // Filter words narrow the list; the rest of the argument is still a name fragment.
    let never = r.run("/list never").await;
    assert!(
        never.contains("ann") && never.contains("2 persons"),
        "{never}"
    );
    assert!(r.run("/list talked").await.contains("0 persons"));
    assert!(r.run("/list persona ann").await.contains("1 persons"));
    assert!(r.run("/list disabled").await.contains("0 persons"));
    r.run("/mode ann disabled").await;
    assert!(r.run("/list disabled").await.contains("1 persons"));
    assert!(r.run("/list enabled frozen").await.contains("1 persons"));
    r.run("/mode ann frozen").await;
    assert!(r.run("/list enabled frozen").await.contains("2 persons"));
    assert!(r.run("/talk nobody").await.contains("nobody matches"));
    assert!(r.run("/talk bo").await.contains("has no persona"));
    assert!(r.run("hello").await.contains("no channel yet"));
    assert!(r.run("/talk ann").await.contains("talking to ann"));

    r.script.0.lock().unwrap().extend([
        Reply::Say("(Ann pours tea)\nCooler water, Doc [#u1]. Always."),
        Reply::Fail("overloaded"),
        Reply::Say("Better now."),
    ]);
    let first = r.run("how do I brew jasmine tea?").await;
    assert!(
        first.starts_with("ann is typing...\nann: Ann pours tea\nCooler water, Doc. Always.\n"),
        "{first:?}"
    );
    assert!(!first.contains("[#"), "{first:?}");
    assert!(
        first.contains("sources: 1  (/sources to show)") && !first.contains("Tea page"),
        "{first:?}"
    );
    assert!(!first.contains("thin archive"), "{first:?}");
    // The prompt carries the user's own name, not the channel's speaker.
    let prompt = r.session.prompt();
    assert!(prompt.starts_with("[ann] Doc"), "{prompt:?}");
    assert!(first.contains("1 call,"), "{first:?}");

    let failed = r.run("and the water?").await;
    assert!(
        failed.contains("error:") && failed.contains("overloaded"),
        "{failed:?}"
    );

    let again = r.run("thanks").await;
    assert!(again.contains("ann: Better now."), "{again:?}");

    // The sources unfold on request.
    let unfolded = r.run("/sources").await;
    assert!(
        unfolded.contains("sources (1):\n  1. Tea page"),
        "{unfolded:?}"
    );
    assert!(!unfolded.contains("jasmine tea needs"), "{unfolded:?}");
    // Then an entry shows its text.
    let entry = r.run("/sources 1 1").await;
    assert!(
        entry.contains("Ann said the jasmine tea needs cooler water"),
        "{entry:?}"
    );
    assert!(r.run("/source 1").await.contains("jasmine tea needs"));
    assert!(r.run("/sources 1 2").await.contains("no entry 2"));
    assert!(r.run("/sources 2").await.contains("no reply with sources"));

    let history = r.run("/history 2").await;
    assert!(history.contains("ann: Better now."), "{history:?}");
    // The top of a history carries the day of its first message.
    let first = history.lines().next().unwrap_or_default();
    assert!(
        first.matches('/').count() == 2 && first.trim_end().ends_with(|c: char| c.is_ascii_digit()),
        "{history:?}"
    );
    // Taking the last message back drops it and its reply and returns its text.
    let resent = r.run("/resend").await;
    assert!(resent.contains("took back 2 messages"), "{resent:?}");
    assert_eq!(r.session.take_prefill().as_deref(), Some("thanks"));
    let after = r.run("/history 10").await;
    assert!(!after.contains("Better now."), "{after:?}");
    assert!(
        after.contains("Cooler water, Doc. Always.") && after.contains("and the water?"),
        "{after:?}"
    );
    assert!(!after.contains("thanks"), "{after:?}");
    assert!(r.run("/resend 9").await.contains("no message of yours"));
    assert!(r.session.take_prefill().is_none());

    let stats = r.run("/stats").await;
    assert!(
        stats.contains("direct") && stats.contains("model-a") && stats.contains("total"),
        "{stats:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn search_runs_retrieval_as_the_current_speaker_without_a_model_call() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    let found = r.run("/search jasmine tea").await;
    assert!(
        found.contains("as ann") && found.contains("Tea page"),
        "{found}"
    );
    assert!(r.run("/stats").await.contains("no model calls yet"));
    assert!(r.run("/memories").await.contains("no memories"));
    assert!(r.run("/memories ann").await.contains("no memories"));
    let group = r.run("/group ann bo").await;
    assert!(group.contains("has no persona"), "{group}");
    // A corpus without a host layer still has the neutral host.
    assert!(!r.run("/host").await.contains("no host"));
}

fn host_called(action: api::views::ToolAction) -> api::port::Event {
    api::port::Event::ToolCalled(api::events::ToolCalled {
        channel: api::types::ChannelId("1".into()),
        message: api::types::MessageId("1".into()),
        author: api::types::Author::Host,
        action,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn go_takes_a_choice_the_host_offered_and_name_sets_the_users_name() {
    use api::port::Sink;
    use api::types::PersonId;
    use api::views::ToolAction;
    let mut r = rig().await;
    let person = |id: &str| api::types::PersonRef {
        id: PersonId(id.into()),
        name: id.into(),
        pronoun: None,
    };
    let group = r
        .engine
        .create_group(vec![PersonId("ann".into()), PersonId("cy".into())], None)
        .await
        .unwrap();
    assert!(r.run("/go 1").await.contains("offered nothing"));

    // The host's tool calls become a numbered list after its reply.
    let find = ToolAction::FindPeople {
        topic: "tea".into(),
        persons: vec![person("ann")],
    };
    let host = r.engine.host_channel().await.unwrap();
    let message = {
        let w = world::World::open(Home::new(&r._home.0).save_path("default")).unwrap();
        let calls = serde_json::to_value([&find]).unwrap();
        let id = world::message::append(
            &w,
            world::ChannelId(host.0.parse().unwrap()),
            &world::Actor::Host,
            "Here.",
            Some(&calls),
            None,
            1,
        )
        .unwrap();
        api::types::MessageId(id.to_string())
    };
    r.show
        .emit(api::port::Event::ToolCalled(api::events::ToolCalled {
            channel: host,
            message,
            author: api::types::Author::Host,
            action: find,
        }));
    r.show.emit(host_called(ToolAction::CreateGroup {
        members: vec![person("ann"), person("cy")],
        channel: Some(group),
        purpose: None,
    }));
    r.session.offers_for_test();
    let listed = r.out.take();
    assert!(
        listed.contains("1 talk to ann") && listed.contains("2 open group: ann, cy"),
        "{listed}"
    );
    assert!(r.run("/go 3").await.contains("no such choice"));
    assert!(r.run("/go 2").await.contains("group with Doc, ann, cy"));
    assert!(r.session.prompt().starts_with("[Doc, ann, cy]"));
    assert!(r.run("/go 1").await.contains("talking to ann"));
    assert!(r.session.prompt().starts_with("[ann]"));

    assert!(r.run("/name").await.contains("usage"));
    assert!(
        r.run("/name Dr. Who")
            .await
            .contains("you are called Dr. Who now")
    );
    assert!(
        r.session.prompt().contains("Dr. Who>"),
        "{}",
        r.session.prompt()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_persons_suggestion_is_a_numbered_choice_and_only_going_makes_the_group() {
    use api::port::Sink;
    use api::types::PersonId;
    use api::views::ToolAction;
    let mut r = rig().await;
    let person = |id: &str| api::types::PersonRef {
        id: PersonId(id.into()),
        name: id.into(),
        pronoun: None,
    };
    // The suggestion is a stored line of ann's message, as it is in a real turn.
    let offer = ToolAction::CreateGroup {
        members: vec![person("ann"), person("cy")],
        channel: None,
        purpose: Some("plan a party".into()),
    };
    let direct = r.engine.open_direct(PersonId("ann".into())).await.unwrap();
    let message = {
        let w = world::World::open(Home::new(&r._home.0).save_path("default")).unwrap();
        let calls = serde_json::to_value([&offer]).unwrap();
        let id = world::message::append(
            &w,
            world::ChannelId(direct.0.parse().unwrap()),
            &world::Actor::Person(world::PersonId("ann".into())),
            "shall we?",
            Some(&calls),
            None,
            1,
        )
        .unwrap();
        api::types::MessageId(id.to_string())
    };
    let called = |action| {
        api::port::Event::ToolCalled(api::events::ToolCalled {
            channel: direct.clone(),
            message: message.clone(),
            author: api::types::Author::Person {
                id: PersonId("ann".into()),
            },
            action,
        })
    };
    r.show.emit(called(offer.clone()));
    r.session.offers_for_test();
    let listed = r.out.take();
    assert!(listed.contains("1 start a group: ann, cy"), "{listed}");
    // Nothing was made or entered by the suggestion itself.
    assert!(!r.session.prompt().starts_with("[Doc, ann, cy]"));
    assert!(r.run("/go 1").await.contains("group with Doc, ann, cy"));
    assert!(r.session.prompt().starts_with("[Doc, ann, cy]"));
    // The purpose is the group's topic.
    let w = world::World::open(Home::new(&r._home.0).save_path("default")).unwrap();
    let topics: Vec<_> = world::channel::list(&w)
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == world::ChannelKind::Group)
        .map(|c| c.topic)
        .collect();
    assert_eq!(topics, [Some("plan a party".to_string())]);
    drop(w);
    // Taking it again opens the same group instead of making another.
    r.run("/talk ann").await;
    assert!(r.run("/go 1").await.contains("group with Doc, ann, cy"));
    let w = world::World::open(Home::new(&r._home.0).save_path("default")).unwrap();
    let made = world::channel::list(&w)
        .unwrap()
        .iter()
        .filter(|c| c.kind == world::ChannelKind::Group)
        .count();
    assert_eq!(made, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hosts_channel_list_becomes_choices_that_switch_to_existing_conversations() {
    let mut r = rig_with(WORDING, true).await;
    r.script.0.lock().unwrap().extend([
        Reply::Say("Hello."),
        Reply::Say("Present."),
        Reply::Say("Here too."),
    ]);
    r.run("/talk ann").await;
    r.run("hi").await;
    r.run("/group ann cy").await;
    // Speaking to everyone settles who answers without a model call.
    r.run("good morning everyone").await;

    r.run("/host").await;
    r.script.0.lock().unwrap().extend([
        Reply::Tool("list_channels", json!({})),
        Reply::Say("Two are open. Choose one from the list."),
    ]);
    let out = r.run("how do I get back to a conversation?").await;
    assert!(
        out.contains("1 open group: ann, cy") && out.contains("2 talk to ann"),
        "{out}"
    );
    assert!(out.contains("/go <n> takes you there"), "{out}");
    assert!(r.run("/go 2").await.contains("talking to ann"));
    assert!(r.session.prompt().starts_with("[ann]"));
    assert!(r.run("/go 1").await.contains("group with Doc, ann, cy"));
    assert!(r.session.prompt().starts_with("[Doc, ann, cy]"));
}

/// Every command the host's terminal guide names. The pack's own guide test keeps the same
/// list; the parser must know them all.
const GUIDE_COMMANDS: [&str; 19] = [
    "talk", "group", "host", "go", "history", "reply", "forward", "fav", "resend", "sources",
    "name", "memories", "forget", "edit", "restore", "tier", "save", "wrapup", "help",
];

#[test]
fn the_terminal_guide_names_only_commands_the_parser_knows() {
    use agent::assemble::{Ctx, guide};
    use agent::text::{Names as Text, Wording};
    let wording = Wording::new(&Default::default());
    let names = Text::new("<U>", None, &wording);
    let ctx = Ctx {
        wording: &wording,
        names: &names,
        scene: ("(", ")"),
    };
    let text = guide(&ctx, agent::Frontend::Terminal);
    let mut named: Vec<&str> = text
        .split_whitespace()
        .filter_map(|w| w.strip_prefix('/'))
        .map(|w| w.trim_end_matches(|c: char| !c.is_ascii_lowercase()))
        .filter(|w| !w.is_empty())
        .collect();
    named.sort_unstable();
    named.dedup();
    let mut expected = GUIDE_COMMANDS.to_vec();
    expected.sort_unstable();
    assert_eq!(named, expected);
    for c in GUIDE_COMMANDS {
        let unknown = matches!(parse(&format!("/{c}")), Command::Unknown(_));
        assert!(!unknown, "/{c} is in the guide but not a command");
    }
    // The app's guide carries none of them.
    assert!(!guide(&ctx, agent::Frontend::App).contains("/talk"));
}

fn activity(who: &str, state: api::events::ActivityState) -> api::port::Event {
    api::port::Event::TurnActivity(api::events::TurnActivity {
        channel: api::types::ChannelId("1".into()),
        author: api::types::Author::Person {
            id: api::types::PersonId(who.into()),
        },
        state,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_typing_line_names_whoever_generates_once_per_turn() {
    use api::events::ActivityState::{Done, Thinking, Tool, Writing};
    use api::port::Sink;
    let r = rig().await;
    // A group: ann answers (thinking, a lookup, thinking, writing), then bo.
    for (who, state) in [
        ("ann", Thinking),
        (
            "ann",
            Tool {
                name: "search".into(),
            },
        ),
        ("ann", Thinking),
        ("ann", Writing),
        ("ann", Done),
        ("bo", Thinking),
        ("bo", Writing),
        ("bo", Done),
    ] {
        r.show.emit(activity(who, state));
    }
    assert_eq!(
        r.out.take(),
        "ann is typing...\nann is looking things up...\nbo is typing...\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_label_lists_three_names_and_counts_the_rest() {
    let r = rig().await;
    let names = |n: usize| (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>();
    let label = |n| r.names.group_label(&names(n));
    assert_eq!(label(2), "p0, p1");
    assert_eq!(label(3), "p0, p1, p2");
    assert_eq!(label(5), "p0, p1, p2 +2");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrapup_ends_the_conversation_and_a_hung_turn_can_be_abandoned() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    let done = r.run("/wrapup").await;
    assert!(
        done.contains("wrapped up; no memories were written"),
        "{done}"
    );

    // A turn whose endpoint never answers is background work; cancelling ends it.
    r.script.0.lock().unwrap().push_back(Reply::Hang);
    let channel = r
        .engine
        .open_direct(api::types::PersonId("ann".into()))
        .await
        .unwrap();
    r.engine
        .send_message(channel, "hello?".into(), None, None)
        .await
        .unwrap();
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(300), r.bridge.idle());
    assert!(waiting.await.is_err(), "the turn should still be running");
    r.bridge.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(5), r.bridge.idle())
        .await
        .expect("cancelled work ends");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_lines_say_how_to_send_in_the_corpus_wording() {
    let plain = rig().await;
    let [typing, start] = super::intro_lines(&plain.names);
    assert_eq!(typing, "Enter: new line · Option/Alt-Enter: send");
    assert!(start.contains("/help"), "{start}");
    assert_eq!(
        plain.names.text("cli.typing.more"),
        "Option/Alt-Enter: send"
    );

    let worded = rig_wording(
        r#"{"user.you": "Doc", "cli.typing": "line / send", "cli.typing.more": "send key"}"#,
    )
    .await;
    assert_eq!(super::intro_lines(&worded.names)[0], "line / send");
    assert_eq!(worded.names.text("cli.typing.more"), "send key");
}

#[tokio::test(flavor = "multi_thread")]
async fn lang_switches_the_terminal_wording_at_once_and_keeps_the_choice_in_the_home() {
    let mut r = rig_wording(
        r#"{"user.you": "Doc", "host.name": "Host", "cli.list.count.persona": "{n} others", "cli.lang.set": "now {language}"}"#,
    )
    .await;
    assert!(r.run("/list").await.contains(" others"));
    let set = r.run("/lang en").await;
    assert!(set.contains("interface language is now English"), "{set}");
    // The corpus's phrasing is gone; the built-in English is back, with no restart.
    let listed = r.run("/list").await;
    assert!(listed.contains("persons with a persona"), "{listed}");
    assert!(r.run("/lang").await.contains("interface language: English"));
    assert_eq!(
        Home::new(&r._home.0).interface_language(),
        Some(api::views::InterfaceLanguage::English)
    );
    assert!(r.run("/lang corpus").await.contains("now "));
    assert!(r.run("/list").await.contains(" others"));
    assert!(r.run("/lang klingon").await.contains("usage: /lang"));
}

#[tokio::test]
async fn the_first_run_questions_are_optional_and_asked_once_per_home() {
    let home = TempHome::new();
    let h = Home::new(&home.0);
    let engine = Engine::open(h.clone(), None, application::Ports::default()).unwrap();
    engine.new_save("main".into()).await.unwrap();
    engine.switch_save("main".into()).await.unwrap();
    let names = Names::load(&engine).await.unwrap();
    assert!(super::setup::needs_first_run(&engine).await);

    // The picture step takes a path to an image file and stores it with the app's command.
    let picture = home.0.join("me.png");
    let png = media::base64_decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    std::fs::write(&picture, &png).unwrap();
    assert!(engine.user_avatar().await.unwrap().is_none());
    let path = picture.display().to_string();
    let mut ask = Script::new(&["2", "Rowan", "03-14", "Likes tea", &path], &[]);
    super::setup::first_run(&engine, &names, &mut ask).await;
    let avatar = engine.user_avatar().await.unwrap().unwrap();
    assert_eq!(
        avatar.path,
        format!("data:image/png;base64,{}", media::base64_encode(&png))
    );
    let s = engine.settings().await.unwrap();
    assert_eq!(s.user_name.as_deref(), Some("Rowan"));
    assert_eq!(s.birthday.map(|d| (d.month, d.day)), Some((3, 14)));
    assert_eq!(s.bio.as_deref(), Some("Likes tea"));
    assert_eq!(
        h.interface_language(),
        Some(api::views::InterfaceLanguage::English)
    );
    assert!(!super::setup::needs_first_run(&engine).await);

    // Skipping everything still records the language, so the questions do not return.
    let other = TempHome::new();
    let oh = Home::new(&other.0);
    let e2 = Engine::open(oh.clone(), None, application::Ports::default()).unwrap();
    e2.new_save("main".into()).await.unwrap();
    e2.switch_save("main".into()).await.unwrap();
    let n2 = Names::load(&e2).await.unwrap();
    super::setup::first_run(&e2, &n2, &mut Script::new(&["", "", "", "", ""], &[])).await;
    // Skipped: no picture was set.
    assert_eq!(e2.user_avatar().await.unwrap(), None);
    // A path that is not a picture is said so and changes nothing.
    let junk = other.0.join("notes.txt");
    for bytes in [b"plain text".as_slice(), b"\x89PNG"] {
        std::fs::write(&junk, bytes).unwrap();
        let mut bad = Script::new(&[&junk.display().to_string()], &[]);
        super::setup::avatar_step(&e2, &n2, &mut bad).await;
        assert_eq!(e2.user_avatar().await.unwrap(), None);
        assert_eq!(bad.said.last(), Some(&n2.text("cli.first.avatar.invalid")));
    }
    assert_eq!(e2.settings().await.unwrap().user_name, None);
    assert_eq!(
        oh.interface_language(),
        Some(api::views::InterfaceLanguage::Corpus)
    );
    assert!(!super::setup::needs_first_run(&e2).await);

    // A language chosen elsewhere (the app shares it) does not skip the questions on a new
    // save: only the save's own flag does, and then the language is not asked again.
    e2.new_save("second".into()).await.unwrap();
    e2.switch_save("second".into()).await.unwrap();
    assert!(super::setup::needs_first_run(&e2).await);
    let mut again = Script::new(&["Ash", "", ""], &[]);
    super::setup::first_run(&e2, &n2, &mut again).await;
    assert_eq!(
        e2.settings().await.unwrap().user_name.as_deref(),
        Some("Ash")
    );
    assert!(!super::setup::needs_first_run(&e2).await);
}

/// Two memories in the world, written the way a wrap-up would.
async fn plant_memories(r: &Rig) {
    {
        let w = world::World::open_existing(r.engine.home().world().unwrap(), None).unwrap();
        for text in ["Ann likes jasmine tea", "Bo works at the forge"] {
            w.execute(
                "INSERT INTO fact(author, audience_kind, kind, text, created_at)
                     VALUES ('user', 'world', 'fact', ?1, 0)",
                [text],
            )
            .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn memories_are_numbered_and_can_be_forgotten_restored_and_edited() {
    let mut r = rig().await;
    assert!(r.run("/forget 1").await.contains("/memories first"));
    plant_memories(&r).await;
    let listed = r.run("/memories").await;
    assert!(
        listed.contains("1. [fact] Ann likes jasmine tea")
            && listed.contains("2. [fact] Bo works at the forge"),
        "{listed}"
    );
    assert!(r.run("/forget 9").await.contains("no such memory"));
    assert!(r.run("/forget 1").await.contains("deleted"));
    // Numbers are stale once something changed.
    assert!(r.run("/forget 1").await.contains("/memories first"));

    let listed = r.run("/memories").await;
    assert!(
        listed.contains("1. [fact] Bo works at the forge")
            && listed.contains("2. [fact] Ann likes jasmine tea  (deleted)"),
        "{listed}"
    );
    assert!(r.run("/edit 2 nope").await.contains("/restore it first"));
    assert!(r.run("/restore 1").await.contains("not deleted"));
    assert!(r.run("/restore 2").await.contains("restored"));
    let again = r.run("/memories").await;
    let bo = again
        .lines()
        .find(|l| l.contains("Bo works"))
        .and_then(|l| l.split('.').next())
        .unwrap()
        .to_owned();
    let edit = format!("/edit {bo} Bo moved to the tea house");
    assert!(r.run(&edit).await.contains("rewritten"));
    let listed = r.run("/memories").await;
    assert!(
        listed.contains("[fact] Bo moved to the tea house")
            && listed.contains("Bo works at the forge  (deleted)"),
        "{listed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tier_and_quiet_hours_show_and_set() {
    let mut r = rig().await;
    assert!(r.run("/tier").await.contains("tier middle"));
    let out = r.run("/tier extra-high").await;
    assert!(out.contains("tier extra_high"), "{out}");
    assert!(out.contains("up to 7 visits a day"), "{out}");
    assert!(r.run("/tier low").await.contains("up to 2 visits a day"));
    assert!(
        r.run("/tier nonsense")
            .await
            .contains("levels: low, middle")
    );
    assert!(
        r.run("/quiet 23:00-07:00")
            .await
            .contains("on, 23:00 to 07:00")
    );
    assert!(r.run("/quiet off").await.contains("quiet hours off"));
    assert!(r.run("/quiet").await.contains("quiet hours off"));
    assert!(r.run("/quiet on").await.contains("quiet hours on"));
    assert!(r.run("/quiet 25:00-07:00").await.contains("24-hour"));
    assert!(r.run("/quiet noon").await.contains("usage"));
}

#[tokio::test(flavor = "multi_thread")]
async fn saves_list_switch_and_ask_before_deleting() {
    let mut r = rig().await;
    plant_memories(&r).await;
    let listed = r.run("/save").await;
    assert!(listed.starts_with("* default"), "{listed}");
    assert!(r.run("/save new second").await.contains("created second"));
    assert!(r.run("/save new SECOND").await.contains("already exists"));
    assert!(r.run("/save new a/b").await.contains("not a usable name"));

    r.run("/talk ann").await;
    assert!(
        r.run("/save switch second")
            .await
            .contains("now playing second")
    );
    // The new world is empty, and the old channel is not there.
    assert!(r.run("/memories").await.contains("no memories"));
    assert!(r.run("hello").await.contains("no channel yet"));
    assert!(r.session.prompt().contains("[-]"));
    let both = r.run("/save").await;
    assert!(
        both.contains("* second") && both.contains("  default"),
        "{both}"
    );

    // The save in use is protected; another asks first, and a no (or anything else) keeps it.
    assert!(r.run("/save delete second").await.contains("save in use"));
    r.run("/save delete default").await;
    assert!(r.session.prompt().contains("(y/n)"));
    assert!(r.run("n").await.contains("cancelled"));
    assert!(r.run("/save").await.contains("default"));
    r.run("/save delete default").await;
    let del = r.run("y").await;
    assert!(del.contains("deleted default"), "{del}");
    assert!(!r.run("/save").await.contains("default"));
    assert!(r.run("/save switch default").await.contains("no such save"));
}

#[tokio::test(flavor = "multi_thread")]
async fn saves_export_and_import_through_a_file() {
    let mut r = rig().await;
    plant_memories(&r).await;
    let file = r._home.0.join("out.sqlite");
    let cmd = format!("/save export default \"{}\"", file.display());
    assert!(r.run(&cmd).await.contains("wrote"));
    // A second export to the same place asks before replacing.
    r.run(&cmd).await;
    assert!(r.session.prompt().contains("replace it? (y/n)"));
    assert!(r.run("no").await.contains("cancelled"));
    r.run(&cmd).await;
    assert!(r.run("y").await.contains("wrote"));

    let import = format!("/save import \"{}\" copy", file.display());
    assert!(r.run(&import).await.contains("imported as copy"));
    assert!(r.run(&import).await.contains("already exists"));
    r.run("/save switch copy").await;
    let listed = r.run("/memories").await;
    assert!(listed.contains("Ann likes jasmine tea"), "{listed}");

    std::fs::write(r._home.0.join("junk.sqlite"), b"nothing").unwrap();
    let junk = format!(
        "/save import \"{}\"",
        r._home.0.join("junk.sqlite").display()
    );
    assert!(r.run(&junk).await.contains("not a world database"));
}

#[tokio::test(flavor = "multi_thread")]
async fn help_lists_every_name_the_parser_accepts() {
    let mut r = rig().await;
    let help = r.run("/help").await;
    let words: Vec<&str> = help
        .split(|c: char| c.is_whitespace() || c == ',' || matches!(c, ')' | '('))
        .collect();
    let names = [
        "list",
        "ls",
        "talk",
        "t",
        "group",
        "g",
        "host",
        "chats",
        "c",
        "chat",
        "who",
        "mode",
        "archive",
        "unarchive",
        "rename",
        "members",
        "invite",
        "remove",
        "leave",
        "read",
        "library",
        "lib",
        "clock",
        "time",
        "find",
        "waiting",
        "birthday",
        "go",
        "open",
        "name",
        "bio",
        "password",
        "wrapup",
        "memories",
        "mem",
        "forget",
        "restore",
        "done",
        "drop",
        "edit",
        "tier",
        "lang",
        "quiet",
        "save",
        "logout",
        "history",
        "h",
        "resend",
        "r",
        "sources",
        "src",
        "source",
        "search",
        "s",
        "stats",
        "storage",
        "about",
        "help",
        "?",
        "quit",
        "exit",
        "q",
    ];
    for name in names {
        assert!(
            !matches!(parse(&format!("/{name}")), Command::Unknown(_)),
            "/{name} is not a command"
        );
        assert!(
            words.contains(&format!("/{name}").as_str()),
            "/{name} in /help"
        );
    }
    assert!(matches!(parse("/lang zh"), Command::Lang(Some(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn help_is_grouped_and_takes_the_corpus_wording() {
    let mut r = rig().await;
    let help = r.run("/help").await;
    let at = |needle: &str| {
        help.find(needle)
            .unwrap_or_else(|| panic!("{needle} in {help}"))
    };
    let order = [
        "Conversation",
        "Channels",
        "Memories",
        "Saves",
        "Settings",
        "Other",
    ];
    assert!(order.windows(2).all(|w| at(w[0]) < at(w[1])), "{help}");
    for cmd in [
        "/save switch",
        "/forget <n>",
        "/tier [level]",
        "/quiet",
        "/wrapup",
        "Enter: new line",
    ] {
        assert!(help.contains(cmd), "{cmd}");
    }
    assert!(!help.contains("Ctrl-J"));

    // The default names the host through the corpus's word for it.
    assert!(!help.contains("{host}") && help.contains("whether Hostess is available"));
    let mut worded = rig_wording(
        r#"{"host.name": "Hostess", "cli.help.memories": "MEMORY-GROUP for {host}", "cli.typing": "SEND-KEY"}"#,
    )
    .await;
    let help = worded.run("/help").await;
    assert!(
        help.contains("MEMORY-GROUP for Hostess") && help.contains("SEND-KEY"),
        "{help}"
    );
    assert!(help.contains("whether Hostess is available"), "{help}");
}

#[tokio::test(flavor = "multi_thread")]
async fn arrivals_run_the_tick_without_a_model_call_when_nothing_is_due() {
    let mut r = rig().await;
    // Nothing is idle or due: no endpoint is asked (the script is empty and would panic).
    r.session.arrivals(true).await;
    r.session.arrivals(false).await;
    assert!(r.out.take().is_empty() || !r.out.take().contains("error"));
}

#[tokio::test]
async fn tab_completes_persons_with_a_persona_and_follows_the_saves() {
    let mut r = rig().await;
    let names = |r: &Rig, line: &str| -> Vec<String> {
        r.completions
            .complete(line, line.len())
            .1
            .into_iter()
            .map(|p| p.display)
            .collect()
    };
    // Ann and Cy have personas, Bo has none; the alias reaches Ann.
    let all = names(&r, "/talk ");
    assert!(all.iter().any(|n| n == "Annie"), "{all:?}");
    assert!(
        !all.iter().any(|n| n.to_lowercase().starts_with("bo")),
        "{all:?}"
    );
    assert_eq!(names(&r, "/talk Ann").len(), 2, "display name and alias");
    // Any alias kind completes, but only for talkable persons.
    assert_eq!(names(&r, "/talk Lady"), ["Lady A"]);
    // A new save is offered at once, and one that was deleted no longer is.
    assert_eq!(names(&r, "/save switch sec"), Vec::<String>::new());
    r.run("/save new second").await;
    assert_eq!(names(&r, "/save switch sec"), ["second"]);
    // Switching keeps the lists current: the save just left is offered as well.
    r.run("/save switch second").await;
    assert_eq!(names(&r, "/save switch def"), ["default"]);
    assert_eq!(names(&r, "/talk Lady"), ["Lady A"]);
    r.run("/save switch default").await;
    r.run("/save delete second").await;
    r.run("y").await;
    assert_eq!(names(&r, "/save switch sec"), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn resend_after_a_failed_turn_takes_back_the_unanswered_message() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Fail("overloaded"));
    assert!(r.run("how is the tea?").await.contains("overloaded"));
    let out = r.run("/resend").await;
    assert!(out.contains("took back 1 message;"), "{out}");
    assert_eq!(r.session.take_prefill().as_deref(), Some("how is the tea?"));
    assert!(!r.run("/history 10").await.contains("how is the tea?"));
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_a_message_of_the_chat_and_regen_writes_the_last_reply_again() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("A clumsy first line."));
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("A kinder one."));
    r.run("how is the tea?").await;
    let out = r.run("/regen").await;
    assert!(out.contains("A kinder one."), "{out}");
    let history = r.run("/history 10").await;
    assert!(!history.contains("clumsy"), "{history:?}");
    assert!(history.contains("how is the tea?"), "{history:?}");
    // The numbered list says which message goes.
    assert!(r.run("/delete 1").await.contains("message removed"));
    let after = r.run("/history 10").await;
    assert!(
        !after.contains("how is the tea?") && after.contains("A kinder one."),
        "{after:?}"
    );
    assert!(r.run("/regen extra").await.contains("usage: /regen"));
}

/// Passwords the session will be asked for, in order; each prompt is recorded.
fn answers(r: &mut Rig, typed: &[&str]) -> Arc<std::sync::Mutex<Vec<String>>> {
    let queue: std::collections::VecDeque<String> = typed.iter().map(|s| (*s).to_owned()).collect();
    let queue = std::sync::Mutex::new(queue);
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    r.session.set_secret(move |prompt| {
        log.lock().unwrap().push(prompt.to_owned());
        queue.lock().unwrap().pop_front()
    });
    asked
}

#[tokio::test]
async fn startup_unlocks_only_the_save_selected_by_the_engine() {
    let dir = TempHome::new();
    let home = Home::new(&dir.0);
    home.create().unwrap();
    let path = home.save_path("vault");
    drop(world::World::open(&path).unwrap());
    world::cipher::encrypt(&path, "correct").unwrap();
    home.set_current_save("vault").unwrap();
    let engine = Engine::open(home.clone(), None, application::Ports::default()).unwrap();
    // Another process changes the next launch. The current one still owns vault.
    home.clear_current_save().unwrap();
    assert!(super::unlock_at_start(&engine, |_| None).await.is_err());
    let mut prompts = Vec::new();
    let error = super::unlock_at_start(&engine, |prompt| {
        prompts.push(prompt.to_owned());
        Some("wrong".into())
    })
    .await
    .unwrap_err();
    assert_eq!(prompts, ["password for vault: "; 3]);
    assert_eq!(error.to_string(), "wrong password three times");
    assert!(engine.app_status().await.unwrap().locked);
    let mut answers = ["wrong", "correct"].into_iter();
    super::unlock_at_start(&engine, |_| answers.next().map(str::to_owned))
        .await
        .unwrap();
    let status = engine.app_status().await.unwrap();
    assert!(!status.locked);
    assert_eq!(status.save.as_deref(), Some("vault"));
    super::unlock_at_start(&engine, |_| panic!("already unlocked"))
        .await
        .unwrap();
}

#[tokio::test]
async fn unlocking_an_older_save_at_start_leaves_it_at_the_picker() {
    let dir = TempHome::new();
    let home = Home::new(&dir.0);
    home.create().unwrap();
    let path = home.save_path("default");
    {
        let w = world::World::open(&path).unwrap();
        world::meta::write(&w, "0.9.0", None).unwrap();
    }
    world::cipher::encrypt(&path, "pw").unwrap();
    let engine = Engine::open(home, None, application::Ports::default()).unwrap();
    super::unlock_at_start(&engine, |_| Some("pw".into()))
        .await
        .unwrap();
    let status = engine.app_status().await.unwrap();
    assert!(!status.locked && status.save.is_none());
    let saved = engine.check_save("default".into()).await.unwrap().saved;
    assert_eq!(saved.app.as_deref(), Some("0.9.0"));
}

#[tokio::test(flavor = "multi_thread")]
async fn password_turns_encryption_on_changes_it_and_turns_it_off() {
    let mut r = rig().await;
    let file = r._home.0.join("saves/default.sqlite");
    assert!(r.run("/password").await.contains("not encrypted"));
    assert!(r.run("/password off").await.contains("not encrypted"));

    // The warning comes before the question, and a no changes nothing.
    let asked = answers(&mut r, &["one", "one"]);
    let ask = r.run("/password on").await;
    assert!(ask.contains("cannot be recovered"), "{ask}");
    // The question is the prompt, so the line editor cannot draw over it.
    assert!(r.session.prompt().contains("(y/n)"));
    assert_eq!(
        r.session.question(),
        Some("encrypt this save with a password? (y/n)")
    );
    assert!(r.run("n").await.contains("cancelled"));
    assert!(!world::cipher::is_encrypted(&file));
    r.run("/password on").await;
    assert!(r.run("y").await.contains("is encrypted now"));
    assert_eq!(*asked.lock().unwrap(), ["new password: ", "again: "]);
    assert!(world::cipher::is_encrypted(&file));
    assert!(r.run("/save").await.contains("encrypted"));
    assert!(r.run("/password").await.contains("is encrypted"));
    assert!(r.run("/password on").await.contains("already encrypted"));
    // Play goes on over the encrypted file.
    assert!(r.run("/name Dr. Doc").await.contains("Dr. Doc"));

    // Two different new passwords change nothing; a wrong current one is refused.
    answers(&mut r, &["one", "two", "three"]);
    assert!(r.run("/password change").await.contains("did not match"));
    answers(&mut r, &["bad", "two", "two"]);
    assert!(r.run("/password change").await.contains("wrong password"));
    let asked = answers(&mut r, &["one", "two", "two"]);
    assert!(r.run("/password change").await.contains("password changed"));
    assert_eq!(
        *asked.lock().unwrap(),
        ["current password: ", "new password: ", "again: "]
    );
    assert!(world::check_file(&file, Some("one")).is_err());
    world::check_file(&file, Some("two")).unwrap();

    answers(&mut r, &["nope"]);
    r.run("/password off").await;
    assert!(r.run("y").await.contains("wrong password"));
    answers(&mut r, &["two"]);
    r.run("/password off").await;
    assert!(r.run("y").await.contains("is not encrypted now"));
    assert!(!world::cipher::is_encrypted(&file));
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_to_an_encrypted_save_asks_for_its_password() {
    let mut r = rig().await;
    r.run("/save new vault").await;
    let vault = r._home.0.join("saves/vault.sqlite");
    world::cipher::encrypt(&vault, "key").unwrap();
    let listed = r.run("/save").await;
    assert!(
        listed
            .lines()
            .any(|l| l.contains("vault") && l.contains("encrypted")),
        "{listed}"
    );

    // Cancelling, then a wrong password three times, leave the current save as it was.
    let asked = answers(&mut r, &[]);
    assert!(r.run("/save switch vault").await.contains("cancelled"));
    answers(&mut r, &["a", "b", "c"]);
    let out = r.run("/save switch vault").await;
    assert_eq!(out.matches("wrong password").count(), 3, "{out}");
    assert!(r.run("/save").await.contains("* default"));
    assert_eq!(asked.lock().unwrap()[0], "password for vault: ");

    answers(&mut r, &["bad", "key"]);
    let out = r.run("/save switch vault").await;
    assert!(
        out.contains("wrong password") && out.contains("now playing vault"),
        "{out}"
    );
    assert!(r.run("/save").await.contains("* vault"));

    // Copying a save keeps its password; importing an encrypted file asks for it.
    assert!(r.run("/save copy vault twin").await.contains("copied"));
    assert!(world::cipher::is_encrypted(
        r._home.0.join("saves/twin.sqlite")
    ));
    let out = r._home.0.join("out.sqlite");
    r.run(&format!("/save export vault \"{}\"", out.display()))
        .await;
    answers(&mut r, &["wrong", "key"]);
    let imported = r
        .run(&format!("/save import \"{}\" copy2", out.display()))
        .await;
    assert!(
        imported.contains("wrong password") && imported.contains("imported as copy2"),
        "{imported}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_of_other_versions_shows_the_difference_and_loads_only_on_a_yes() {
    let mut r = rig().await;
    r.run("/save new old").await;
    {
        let w = world::World::open(r._home.0.join("saves/old.sqlite")).unwrap();
        world::meta::write(&w, "0.9.0", None).unwrap();
    }
    let out = r.run("/save switch old").await;
    assert!(
        out.contains("old was last opened with other versions"),
        "{out}"
    );
    assert!(
        out.contains("app 0.9.0") && out.contains("it was last opened with an older app"),
        "{out}"
    );
    assert!(
        r.session
            .question()
            .is_some_and(|q| q.contains("Load it anyway?"))
    );
    assert!(r.run("n").await.contains("cancelled"));
    assert!(r.run("/save").await.contains("* default"));

    r.run("/save switch old").await;
    let out = r.run("y").await;
    assert!(out.contains("now playing old"), "{out}");
    let again = r.run("/save switch default").await;
    assert!(again.contains("now playing default"), "{again}");
    let back = r.run("/save switch old").await;
    assert!(
        back.contains("now playing old"),
        "recorded by the load: {back}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_save_list_shows_versions_and_an_earlier_release_gets_the_command_not_a_load() {
    let mut r = rig().await;
    r.run("/save new old").await;
    // One component at a time: the path is shown with the platform's separator.
    let path = r._home.0.join("saves").join("old.sqlite");
    let before = {
        let w = world::World::open(&path).unwrap();
        w.pragma_update(None, "user_version", 7).unwrap();
        drop(w);
        std::fs::read(&path).unwrap()
    };
    let list = r.run("/save list").await;
    assert!(
        list.contains(&format!("app {}", world::meta::APP_VERSION))
            && list.contains(&format!("data format {}", world::SCHEMA_VERSION)),
        "{list}"
    );
    assert!(
        list.contains("data format 7, from an earlier release: needs migration")
            && list.contains(&format!("sermo-migrate {}", path.display())),
        "{list}"
    );
    let out = r.run("/save switch old").await;
    assert!(
        out.contains("earlier release") && out.contains("--in-place"),
        "{out}"
    );
    assert!(r.session.question().is_none(), "nothing to confirm");
    assert!(r.run("/save").await.contains("* default"));
    assert_eq!(std::fs::read(&path).unwrap(), before, "not touched");
}

#[tokio::test(flavor = "multi_thread")]
async fn bio_shows_sets_clears_and_is_bounded() {
    let mut r = rig().await;
    assert!(r.run("/bio").await.contains("no bio"));
    assert!(
        r.run("/bio Runs the night shift.")
            .await
            .contains("bio saved")
    );
    assert!(r.run("/bio").await.contains("bio: Runs the night shift."));
    let long = "x".repeat(world::settings::BIO_MAX + 1);
    assert!(
        r.run(&format!("/bio {long}"))
            .await
            .contains("at most 200 characters")
    );
    assert!(r.run("/bio clear").await.contains("bio cleared"));
    assert!(r.run("/bio").await.contains("no bio"));
}

// ---- first run: the save picker and the setup steps ----

#[tokio::test(flavor = "multi_thread")]
async fn without_a_save_the_picker_leads_and_a_choice_opens_and_records_one() {
    let mut r = rig_full(WORDING, false, false, None).await;
    assert!(r.session.picking());
    r.session.show_picker().await;
    let shown = r.out.take();
    assert!(
        shown.contains("(none yet)") && shown.contains("\"new <name>\""),
        "{shown}"
    );

    // Nothing but a choice makes sense yet.
    assert!(r.run("hello").await.contains("No save is open"));
    assert!(r.run("/talk ann").await.contains("No save is open"));
    assert!(r.run("new a/b").await.contains("not a usable name"));
    assert!(r.run("3").await.contains("no save with that number"));
    assert!(r.session.picking());

    let opened = r.run("new first").await;
    assert!(opened.contains("now playing first"), "{opened}");
    assert!(!r.session.picking());
    let home = Home::new(&r._home.0);
    assert_eq!(home.current_save().as_deref(), Some("first"));
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_clears_the_record_and_returns_to_a_numbered_list_both_clients_read() {
    let mut r = rig().await;
    r.run("/save new second").await;
    let home = Home::new(&r._home.0);
    assert_eq!(home.current_save().as_deref(), Some("default"));

    let out = r.run("/save logout").await;
    assert!(
        out.contains("logged out") && out.contains("Saves in"),
        "{out}"
    );
    assert!(
        out.contains(" 1  ") && out.contains("default") && out.contains("second"),
        "{out}"
    );
    assert!(r.session.picking());
    assert_eq!(home.current_save(), None);
    // The app, starting now, would show its picker too.
    assert_eq!(
        home.start_save(),
        application::home::Start::Pick { missing: None }
    );

    // Pick by number (the list is most recently played first) or by name.
    let names: Vec<String> = r
        .engine
        .saves()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let n = names.iter().position(|s| s == "second").unwrap() + 1;
    let out = r.run(&n.to_string()).await;
    assert!(out.contains("now playing second"), "{out}");
    assert!(!r.session.picking());
    assert_eq!(home.current_save().as_deref(), Some("second"));
    // The shorthand does the same.
    assert!(r.run("/logout").await.contains("logged out"));
    assert!(r.run("quit").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_save_that_is_gone_is_named_in_the_picker() {
    let mut r = rig_full(WORDING, false, false, Some("vanished")).await;
    assert!(r.session.picking());
    r.session.show_picker().await;
    let shown = r.out.take();
    assert!(
        shown.contains("\"vanished\", is not there any more"),
        "{shown}"
    );
}

/// Answers from a list, and keeps what was said.
struct Script {
    answers: VecDeque<Option<String>>,
    secrets: VecDeque<Option<String>>,
    said: Vec<String>,
}

impl Script {
    fn new(answers: &[&str], secrets: &[&str]) -> Self {
        Self {
            answers: answers.iter().map(|a| Some((*a).to_owned())).collect(),
            secrets: secrets.iter().map(|a| Some((*a).to_owned())).collect(),
            said: Vec::new(),
        }
    }
}

impl super::setup::Ask for Script {
    fn line(&mut self, prompt: &str) -> Option<String> {
        self.said.push(prompt.to_owned());
        self.answers.pop_front().flatten()
    }
    fn secret(&mut self, _: &str) -> Option<String> {
        self.secrets.pop_front().flatten()
    }
    fn say(&mut self, text: &str) {
        self.said.push(text.to_owned());
    }
}

#[test]
fn the_corpus_step_explains_a_bad_path_and_remembers_a_good_one() {
    let home = TempHome::new();
    let h = Home::new(&home.0);
    h.create().unwrap();
    let junk = home.0.join("junk.folio");
    std::fs::write(&junk, b"not a database").unwrap();
    let good = corpus(WORDING, false);
    let mut ask = Script::new(
        &[
            "/no/such.folio",
            &junk.display().to_string(),
            &format!("\"{}\"", good.path().display()),
        ],
        &[],
    );
    let chosen = super::setup::corpus(&h, &mut ask).unwrap();
    assert_eq!(chosen, Some(good.path().canonicalize().unwrap()));
    let said = ask.said.join("\n");
    assert!(said.contains("there is no file there"), "{said}");
    assert!(
        said.contains("not a corpus this program can read"),
        "{said}"
    );
    assert_eq!(h.chosen_corpus(), chosen);

    // Empty answer: stop, nothing remembered.
    let other = TempHome::new();
    let oh = Home::new(&other.0);
    oh.create().unwrap();
    assert_eq!(
        super::setup::corpus(&oh, &mut Script::new(&[""], &[])).unwrap(),
        None
    );
    assert_eq!(oh.chosen_corpus(), None);
}

#[tokio::test]
async fn setup_offers_four_operations_and_discovery_keeps_the_chat_interface() {
    let home = TempHome::new();
    let engine = Engine::open(Home::new(&home.0), None, application::Ports::default()).unwrap();
    let names = Names::load(&engine).await.unwrap();
    let mut ask = Script::new(
        &[
            "y",
            "2",
            "mine",
            "https://api.example.invalid/v1",
            "4",
            "typed",
            "",
        ],
        &["sk-test"],
    );
    // Offline discovery fails, so a manually entered id still works.
    assert!(super::setup::endpoints(&engine, &names, super::setup::Gap::Endpoint, &mut ask).await);
    let items: Vec<_> = ask
        .said
        .iter()
        .filter(|s| s.starts_with("  "))
        .map(String::as_str)
        .collect();
    assert_eq!(
        items,
        [
            "  1  chat",
            "  2  models",
            "  3  responses",
            "  4  anthropic"
        ]
    );
    let view = engine.endpoints().await.unwrap();
    assert_eq!(
        view.profiles[0].profile.wire_api,
        api::endpoints::WireApi::Messages
    );
    assert_eq!(view.roles.unwrap().chat.model, "typed");
}

#[tokio::test]
async fn the_endpoints_wizard_writes_a_valid_file_and_the_key_goes_to_the_fake_keychain() {
    let home = TempHome::new();
    let h = Home::new(&home.0);
    // The library's default ports keep keys in memory: the real keychain is not touched.
    let engine = Engine::open(h.clone(), None, application::Ports::default()).unwrap();
    assert_eq!(
        super::setup::gap(&engine).await.unwrap(),
        super::setup::Gap::Endpoint
    );

    let mut ask = Script::new(
        &[
            "y",
            "",
            "mine",
            "not a url",
            "",
            "model-a",
            "",
            "mine",
            "https://api.example.invalid/v1",
            "chat",
            "model-a",
            "model-h",
        ],
        &["sk-secret", "sk-secret"],
    );
    // First pass: "not a url" is refused with a plain reason, then the form runs again.
    let names = Names::load(&engine).await.unwrap();
    assert!(super::setup::endpoints(&engine, &names, super::setup::Gap::Endpoint, &mut ask).await);
    let said = ask.said.join("\n");
    assert!(said.contains("must start with http"), "{said}");
    let text = std::fs::read_to_string(h.endpoints()).unwrap();
    assert!(!text.contains("sk-secret"));
    let parsed = api::endpoints::Endpoints::from_toml(&text).unwrap();
    parsed.validate().unwrap();
    let roles = parsed.roles.unwrap();
    assert_eq!(
        (
            roles.chat.model.as_str(),
            roles.host.unwrap().model.as_str()
        ),
        ("model-a", "model-h")
    );
    assert!(engine.endpoints().await.unwrap().profiles[0].has_key);
    assert_eq!(
        super::setup::gap(&engine).await.unwrap(),
        super::setup::Gap::None
    );

    // Declining changes nothing.
    let fresh = TempHome::new();
    let e2 = Engine::open(Home::new(&fresh.0), None, application::Ports::default()).unwrap();
    let n2 = Names::load(&e2).await.unwrap();
    assert!(
        !super::setup::endpoints(
            &e2,
            &n2,
            super::setup::Gap::Endpoint,
            &mut Script::new(&["n"], &[])
        )
        .await
    );
    assert!(!Home::new(&fresh.0).endpoints().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn history_marks_pictures_and_storage_clears_only_caches() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    let ch = r
        .engine
        .open_direct(api::types::PersonId("ann".into()))
        .await
        .unwrap();
    {
        let ch = world::ChannelId(ch.0.parse().unwrap());
        let w = world::World::open_with(r.engine.home().world().unwrap(), None).unwrap();
        let hash = world::picture::put(&w, "image/png", b"\x89PNG\r\n\x1a\nx").unwrap();
        for (text, meta) in [
            ("with a picture", serde_json::json!({ "picture": hash })),
            ("without one", serde_json::json!({ "picture_lost": true })),
        ] {
            world::message::append(&w, ch, &world::Actor::User, text, None, Some(&meta), 5)
                .unwrap();
        }
    }
    let shown = r.run("/history 5").await;
    assert!(shown.contains("[picture]"), "{shown}");
    assert!(shown.contains("[picture unavailable]"), "{shown}");

    let home = r.engine.home().clone();
    let profiles = r.engine.endpoints().await.unwrap().profiles;
    let speech = media::CacheKey::speech(&profiles[0].profile, "voice", None, "hello");
    let audio = media::MediaCache::new(home.media(), 4096)
        .put(&speech, "mp3", &[0u8; 2048])
        .unwrap();
    let usage = r.run("/storage").await;
    assert!(usage.contains("audio") && usage.contains("2 KB"), "{usage}");
    assert!(usage.contains("pictures in this save: 1"), "{usage}");

    // A no keeps the cache; a yes empties it and nothing else.
    r.run("/storage clear audio").await;
    assert!(r.session.prompt().contains("(y/n)"));
    assert!(r.run("n").await.contains("cancelled"));
    assert!(audio.exists());
    r.run("/storage clear audio").await;
    assert!(r.run("y").await.contains("cleared"));
    assert!(!audio.exists());
    assert!(home.world().unwrap().is_file());
    assert!(r.run("/storage clear saves").await.contains("usage:"));
}

#[tokio::test(flavor = "multi_thread")]
async fn about_shows_the_build_and_checks_for_an_update_at_most_daily() {
    let mut r = rig().await;
    // Automatic checks are off until the person says yes.
    r.engine.set_auto_update_check(true).await.unwrap();
    let about = r.run("/about").await;
    assert!(
        about.contains(&format!("Sermo {}", env!("CARGO_PKG_VERSION"))),
        "{about}"
    );
    assert!(about.contains("Made by alkalimc"), "{about}");
    assert!(
        about.contains("https://github.com/alkalimc/sermo-chat"),
        "{about}"
    );
    assert!(about.contains("Licence Apache-2.0"), "{about}");
    assert!(
        about.contains("Corpus built by Someone, licence CC BY-NC-SA 4.0"),
        "{about}"
    );
    assert!(about.contains("https://example.org/me"), "{about}");
    assert!(about.contains("https://example.org/corpus"), "{about}");
    assert!(about.contains("https://github.com/alkalimc\n"), "{about}");
    assert!(
        about.contains(
            "Update available: 99.0.0, https://github.com/alkalimc/sermo-chat/releases/tag/v99.0.0"
        ),
        "{about}"
    );
    // The result is kept in the home, so the next one is the stored answer.
    assert!(r.engine.home().update_cache().is_some());
    // With automatic checks off and nothing stored, nothing is asked.
    let mut off = rig().await;
    let about = off.run("/about").await;
    assert!(about.contains("Update check: no result yet"), "{about}");
    assert!(off.engine.home().update_cache().is_none());
}

async fn unread_of(r: &Rig, who: &str) -> u32 {
    let list = r.engine.channels().await.unwrap();
    list.iter()
        .find(|c| c.participants.iter().any(|p| p.id.0 == who))
        .map_or(0, |c| c.unread)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_terminal_prints_counts_as_read_in_the_app() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Hello, Doc."));
    assert!(r.run("hi").await.contains("Hello, Doc."));
    assert_eq!(unread_of(&r, "ann").await, 0);

    // A message written while nobody was looking is unread until the channel is entered,
    // and entering it prints the message.
    let ch = r
        .engine
        .open_direct(api::types::PersonId("ann".into()))
        .await
        .unwrap();
    {
        // Another connection to the open save, as the app would be.
        let home = Home::new(&r._home.0);
        let w = world::World::open(home.world().unwrap()).unwrap();
        let who = world::Actor::Person("ann".into());
        let ch = world::ChannelId(ch.0.parse().unwrap());
        world::message::append(&w, ch, &who, "You were away.", None, None, 9_000).unwrap();
    }
    assert_eq!(unread_of(&r, "ann").await, 1);
    r.run("/host").await;
    let out = r.run("/talk ann").await;
    assert!(
        out.contains("1 unread:") && out.contains("You were away."),
        "{out}"
    );
    assert_eq!(unread_of(&r, "ann").await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn conversations_are_listed_opened_archived_and_titled() {
    let mut r = rig().await;
    assert!(r.run("/chats").await.contains("no conversations yet"));
    r.run("/talk ann").await;
    r.script.0.lock().unwrap().push_back(Reply::Say("Hi."));
    r.run("hello").await;
    let listed = r.run("/chats").await;
    assert!(
        listed.contains("  1  ann") && listed.contains("direct"),
        "{listed}"
    );
    assert!(r.run("/chat 9").await.contains("no such conversation"));
    r.run("/talk cy").await;
    assert!(r.run("/chat 1").await.contains("talking to ann"));

    assert!(r.run("/rename Tea hour").await.contains("renamed"));
    assert!(r.run("/chats").await.contains("Tea hour"));
    assert!(r.run("/rename").await.contains("derived"));
    assert!(r.run("/archive").await.contains("archived"));
    assert!(!r.run("/chats").await.contains("ann"));
    assert!(r.run("/chats archived").await.contains("ann"));
    // Opening an archived conversation says so and names the way out; it stays archived.
    r.run("/talk cy").await;
    let opened = r.run("/chats archived").await;
    assert!(opened.contains("ann"), "{opened}");
    let opened = r.run("/chat 1").await;
    assert!(
        opened.contains("talking to ann") && opened.contains("archived; /unarchive"),
        "{opened}"
    );
    assert!(r.run("/chats archived").await.contains("ann"));
    assert!(r.run("/unarchive").await.contains("main list"));
    assert!(r.run("/read").await.contains("marked read: 1 conversation"));
}

#[tokio::test(flavor = "multi_thread")]
async fn history_numbers_feed_reply_forward_and_the_favorites() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    // Numbers come from /history; without one there is nothing to point at.
    assert!(
        r.run("/reply 1 hi")
            .await
            .contains("list the messages first")
    );
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Cooler water."));
    r.run("how do I brew it?").await;
    let listed = r.run("/history").await;
    assert!(
        listed.contains("  1 Doc: how do I brew it?") && listed.contains("  2 ann: Cooler water."),
        "{listed}"
    );
    assert!(r.run("/reply 9 hi").await.contains("no such message"));

    // A reply shows what it answers as a dim line above it.
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Eighty degrees."));
    r.run("/reply 1 and how hot?").await;
    let listed = r.run("/history").await;
    assert!(
        listed.contains("\u{21a9} Doc: how do I brew it?\n  3 Doc: and how hot?"),
        "{listed}"
    );

    // Forwarding to the favorites keeps the words with their author; nothing answers.
    assert!(
        r.run("/forward 2 fav")
            .await
            .contains("forwarded to Favorites")
    );
    assert!(r.run("/forward 2 nobody").await.contains("nobody matches"));
    r.run("/fav").await;
    assert!(r.session.prompt().contains("Favorites"));
    let saved = r.run("/history").await;
    assert!(saved.contains("  1 ann: Cooler water."), "{saved}");
    assert!(!saved.contains("forwarded from"), "{saved}");
    // A note there is stored and nobody is asked.
    r.run("remember this").await;
    let saved = r.run("/history").await;
    assert!(saved.contains("  2 Doc: remember this"), "{saved}");
    assert!(
        r.run("/delete 2")
            .await
            .contains("removed from the favorites")
    );
    assert!(
        !r.run("/history").await.contains("remember this"),
        "gone from the favorites"
    );
    r.run("/talk ann").await;
    // A number from the favorites' list names no message of this chat.
    let refused = r.run("/delete 1").await;
    assert!(!refused.contains("message removed"), "{refused}");

    // Forwarding to a person posts a copy in their channel, and they answer it.
    r.run("/history").await;
    r.script.0.lock().unwrap().push_back(Reply::Say("Noted."));
    assert!(r.run("/forward 2 ann").await.contains("forwarded to ann"));
    let listed = r.run("/history 3").await;
    assert!(listed.contains("forwarded from ann"), "{listed}");
    assert!(listed.contains("Noted."), "{listed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_description_is_edited_and_a_mention_picks_who_answers() {
    let mut r = rig().await;
    assert!(r.run("/topic x").await.contains("no channel yet"));
    r.run("/group ann cy").await;
    // A group with nothing said is not in the list yet.
    r.script.0.lock().unwrap().push_back(Reply::Say("Hello."));
    r.run("ann, hello").await;
    assert!(
        r.run("/topic a pot of tea")
            .await
            .contains("description saved")
    );
    let topic = |r: &Rig| {
        let engine = r.engine.clone();
        async move {
            engine
                .channels()
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.kind == api::views::ChannelKind::Group)
                .and_then(|c| c.topic)
        }
    };
    assert_eq!(topic(&r).await.as_deref(), Some("a pot of tea"));
    assert!(r.run("/topic").await.contains("description cleared"));
    assert_eq!(topic(&r).await, None);

    // `@name` addresses that member, as the bare name does.
    r.script.0.lock().unwrap().push_back(Reply::Say("Here."));
    let said = r.run("@cy are you there?").await;
    assert!(said.contains("cy: Here."), "{said}");
    r.script.0.lock().unwrap().push_back(Reply::Say("Me too."));
    let said = r.run("@ann and you?").await;
    assert!(said.contains("ann: Me too."), "{said}");
    r.run("/talk ann").await;
    assert!(r.run("/topic x").await.contains("not a group"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_can_be_listed_and_deleted_after_asking() {
    let mut r = rig().await;
    r.run("/group ann cy").await;
    // The user is a member too, and the first.
    assert!(r.run("/members").await.contains("Doc, ann, cy"));
    r.run("/leave").await;
    assert!(r.session.prompt().contains("(y/n)"));
    assert!(r.run("n").await.contains("cancelled"));
    r.run("/leave").await;
    assert!(r.run("y").await.contains("group deleted"));
    assert!(r.session.prompt().starts_with("[-]"));
}

#[tokio::test(flavor = "multi_thread")]
async fn people_have_a_profile_and_a_mode() {
    let mut r = rig().await;
    let who = r.run("/who bo").await;
    assert!(who.contains("bo") && who.contains("no persona"), "{who}");
    assert!(
        r.run("/mode ann enabled")
            .await
            .contains("ann is enabled now")
    );
    assert!(r.run("/who ann").await.contains("mode: enabled"));
    assert!(r.run("/mode ann frozen").await.contains("frozen now"));
    r.run("/group ann cy").await;
    assert!(r.run("/mode disabled").await.contains("disabled now"));
    assert!(
        r.run("/mode nobody frozen")
            .await
            .contains("nobody matches")
    );
    assert!(r.run("/waiting").await.contains("nobody is waiting"));
    assert!(r.run("/birthday").await.contains("no birthday"));
    assert!(r.run("/birthday 03-14").await.contains("saved"));
    assert!(r.run("/birthday").await.contains("03-14"));
    assert!(r.run("/birthday 13-40").await.contains("not a date"));
    assert!(r.run("/birthday clear").await.contains("cleared"));
    let clock = r.run("/clock").await;
    assert!(clock.trim().len() >= 16, "{clock:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_endpoint_the_session_is_a_library_and_never_calls_a_model() {
    let mut r = rig_setup(WORDING, false, true, None, false).await;
    r.session.set_no_model(true);
    // The notice is one line; the prompt names the mode.
    let notice = r.session.library_notice(false).unwrap();
    assert!(
        notice.contains("library mode") && !notice.contains('\n'),
        "{notice}"
    );
    assert!(r.session.prompt().starts_with("[library] Doc"));

    // The roster lists everyone, with no word about the host speaking.
    let listed = r.run("/list").await;
    assert!(listed.contains("ann") && listed.contains("bo "), "{listed}");
    assert!(r.run("/who ann").await.contains("ann"));

    // Search needs no conversation; results are numbered and open with /read.
    let found = r.run("/search jasmine tea").await;
    assert!(
        found.contains("1. Tea page") && found.contains("/read <n>"),
        "{found}"
    );
    let read = r.run("/read 1").await;
    assert!(read.contains("Tea page (u1)"), "{read}");
    assert!(
        read.contains("Ann said the jasmine tea needs cooler water"),
        "{read}"
    );
    assert!(r.run("/read u2").await.contains("Bo hammered the blade"));
    assert!(r.run("/read nope").await.contains("no unit \"nope\""));
    assert!(r.run("/read 9").await.contains("no such result"));
    assert!(r.run("/memories").await.contains("no memories"));
    assert!(r.run("/save").await.contains("default"));

    // Talking and the like say what they need; the script would panic on a call.
    for line in ["hello", "/wrapup"] {
        let out = r.run(line).await;
        assert!(out.contains("needs a language model"), "{line}: {out}");
    }
    // Nothing to go back to without an endpoint.
    assert!(r.run("/library off").await.contains("stays on"));
    assert!(r.run("/stats").await.contains("no model calls yet"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_positional_person_in_line_mode_does_not_opt_into_model_calls() {
    let mut r = rig().await;
    r.session.force_library();
    r.session.start(Some("ann")).await;
    assert!(r.out.take().contains("talking to ann"));
    assert!(r.run("hello").await.contains("library mode is on"));
    assert!(r.run("/read u1").await.contains("jasmine"));
    assert!(r.script.1.lock().unwrap().is_empty());
    assert!(r.run("/talk ann").await.contains("back to conversations"));
    r.script.0.lock().unwrap().push_back(Reply::Say("Welcome."));
    assert!(r.run("hello").await.contains("Welcome."));
    assert_eq!(r.script.1.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_group_edits_and_favorites_remain_local_in_the_library() {
    let mut r = rig().await;
    r.run("/group ann cy").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Earlier reply."));
    assert!(r.run("ann, hello").await.contains("Earlier reply."));
    let before = r.script.1.lock().unwrap().len();
    r.run("/library").await;
    assert!(r.run("/topic notes").await.contains("description saved"));
    assert!(r.run("/rename Study").await.contains("renamed"));
    r.run("/remove cy").await;
    assert!(!r.run("/members").await.contains("cy"));
    r.run("/invite cy").await;
    assert!(r.run("/members").await.contains("cy"));
    assert!(r.run("/mode frozen").await.contains("frozen now"));
    assert!(r.run("/history").await.contains("Earlier reply."));
    assert!(r.run("/regen").await.contains("library mode is on"));
    assert!(r.run("/group ann cy").await.contains("Doc, ann, cy"));
    assert!(r.run("ann, hello").await.contains("library mode is on"));
    r.run("/fav").await;
    r.run("a note to myself").await;
    assert!(r.run("/history").await.contains("a note to myself"));
    r.bridge.idle().await;
    assert_eq!(r.script.1.lock().unwrap().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn library_mode_can_be_chosen_and_left_when_a_model_is_set_up() {
    let mut r = rig().await;
    assert!(r.session.library_notice(false).is_none());
    assert!(r.run("/talk ann").await.contains("talking to ann"));
    assert!(r.run("/library").await.contains("nothing here calls"));
    assert!(r.session.prompt().contains("[ann]"));
    let out = r.run("hello").await;
    assert!(out.contains("library mode is on"), "{out}");
    // Opening a unit works in a conversation too; the script is still untouched.
    assert!(r.run("/read u1").await.contains("jasmine"));
    assert!(
        r.run("/library off")
            .await
            .contains("back to conversations")
    );
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Hello again."));
    assert!(r.run("hello").await.contains("Hello again."));

    // `/talk` from the library goes back to conversations: the person can answer.
    r.run("/library").await;
    let requests = r.script.1.lock().unwrap().len();
    assert!(!r.session.set_user("Startup name").await);
    for command in ["/regen", "/bio New bio", "/name New name"] {
        let message = r.run(command).await;
        assert!(
            message.contains("library mode is on"),
            "{command}: {message}"
        );
    }
    assert!(r.run("/bio").await.contains("no bio"));
    assert!(r.run("/history").await.contains("Hello again."));
    assert_eq!(r.script.1.lock().unwrap().len(), requests);
    let out = r.run("/talk ann").await;
    assert!(out.contains("back to conversations"), "{out}");
    assert!(!r.session.prompt().contains("library"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirmation_is_the_prompt_and_an_unclear_answer_is_asked_once_more() {
    let mut r = rig().await;
    let normal = r.session.prompt();
    r.run("/password on").await;
    assert_ne!(r.session.prompt(), normal);
    // Neither yes nor no: asked again, still the prompt; the second time it cancels.
    assert!(r.run("maybe").await.contains("answer y or n"));
    assert!(r.session.question().is_some());
    assert!(r.run("what?").await.contains("cancelled"));
    assert!(r.session.question().is_none());
    assert_eq!(r.session.prompt(), normal);
    // A typed password-looking line is never taken for a yes, and nothing was encrypted.
    let file = r._home.0.join("saves/default.sqlite");
    assert!(!world::cipher::is_encrypted(&file));
    // Passwords come only from the secret reader: a yes then asks for them through it.
    let asked = answers(&mut r, &["one", "one"]);
    r.run("/password on").await;
    assert!(r.run("yes").await.contains("is encrypted now"));
    assert_eq!(*asked.lock().unwrap(), ["new password: ", "again: "]);
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "Windows refuses to rename or replace a file SQLite has open"
)]
async fn a_save_changed_in_another_window_is_reopened_or_the_list_comes_back() {
    let mut r = rig().await;
    let file = r._home.0.join("saves/default.sqlite");
    // Another process encrypts the save by swapping a new file in.
    let part = r._home.0.join("saves/swap.part");
    std::fs::copy(&file, &part).unwrap();
    world::cipher::encrypt(&part, "secret").unwrap();
    std::fs::rename(&part, &file).unwrap();

    // The line typed is not sent anywhere; the password is asked for, hidden.
    let asked = answers(&mut r, &["secret"]);
    let out = r.run("hello").await;
    assert!(out.contains("changed in another window"), "{out}");
    assert_eq!(*asked.lock().unwrap(), ["password for default: "]);
    assert!(out.contains("playing"), "{out}");
    assert!(!r.session.picking());

    // Gone for good: back to the list of saves.
    std::fs::rename(&file, r._home.0.join("saves/else.sqlite")).unwrap();
    let out = r.run("hello").await;
    assert!(out.contains("changed in another window"), "{out}");
    assert!(r.session.picking(), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn away_shows_in_the_prompt_and_writing_ends_it() {
    let mut r = rig().await;
    assert!(r.run("/away").await.contains("away mode off"));
    assert!(!r.session.prompt().contains("away"));
    assert!(r.run("/away on").await.contains("away mode on"));
    assert!(r.run("/away").await.contains("away mode on"));
    assert!(
        r.session.prompt().contains("away"),
        "{}",
        r.session.prompt()
    );
    assert!(r.run("/away soon").await.contains("usage: /away"));
    assert!(r.run("/away off").await.contains("away mode off"));
    assert!(!r.session.prompt().contains("away"));

    // Writing turns it off, with a note.
    r.run("/talk ann").await;
    r.run("/away on").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Welcome back."));
    let out = r.run("hello").await;
    assert!(out.contains("away mode off, since you wrote"), "{out}");
    assert!(out.contains("Welcome back."), "{out}");
    assert!(!r.session.prompt().contains("away"));
    assert!(r.run("/away").await.contains("away mode off"));
}

#[tokio::test(flavor = "multi_thread")]
async fn plans_are_listed_by_class_and_marked_done_or_dropped() {
    let mut r = rig().await;
    {
        let w = world::World::open_existing(r.engine.home().world().unwrap(), None).unwrap();
        let rows = [
            ("fact", "Ann likes jasmine tea", "NULL", "NULL"),
            ("plan", "Send the supply form", "'user'", "1000"),
            (
                "event",
                "Handed in the approval form together",
                "NULL",
                "NULL",
            ),
            ("plan", "Visit the lab", "'both'", "2000"),
        ];
        for (kind, text, owner, due) in rows {
            w.execute(
                &format!(
                    "INSERT INTO fact(author, audience_kind, kind, owner, due, text, created_at)
                     VALUES ('user', 'world', '{kind}', {owner}, {due}, ?1, 0)"
                ),
                [text],
            )
            .unwrap();
        }
    }
    let listed = r.run("/memories").await;
    // Grouped by class in the order facts, plans, events; numbers follow what is on screen.
    let at = |needle: &str| {
        listed
            .find(needle)
            .unwrap_or_else(|| panic!("{needle}: {listed}"))
    };
    assert!(at("Facts") < at("1. [fact] Ann likes") && at("1. [fact]") < at("Plans"));
    assert!(at("2. [plan] Send the supply form") < at("3. [plan] Visit the lab"));
    assert!(at("3. [plan]") < at("Events") && at("Events") < at("4. [event] Handed in"));
    assert!(
        listed.contains("yours to do; open") && listed.contains("both; open"),
        "{listed}"
    );

    assert!(r.run("/done 1").await.contains("not a plan"));
    assert!(r.run("/done 2").await.contains("marked done"));
    assert!(
        r.run("/drop 3").await.contains("/memories first"),
        "numbers are stale"
    );
    let listed = r.run("/memories").await;
    assert!(listed.contains("done"), "{listed}");
    assert!(r.run("/drop 3").await.contains("dropped"));
    let listed = r.run("/memories").await;
    assert!(
        listed.contains("dropped") && listed.contains("done"),
        "{listed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn who_with_the_hosts_name_prints_the_hosts_page() {
    let mut r = rig().await;
    for who in ["/who host", "/who Host"] {
        let page = r.run(who).await;
        assert!(page.contains("The assistant of this place."), "{page}");
        assert!(page.contains("What it does:"), "{page}");
        assert!(page.contains("/about"), "{page}");
        assert!(!page.contains("trust"), "{page}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_is_titled_with_the_user_first_and_a_direct_chat_is_not() {
    let mut r = rig().await;
    let opened = r.run("/group ann cy").await;
    assert!(opened.contains("Doc, ann, cy"), "{opened}");
    let direct = r.run("/talk ann").await;
    assert!(!direct.contains("Doc, ann"), "{direct}");
}

#[tokio::test]
async fn the_update_question_is_asked_once_and_only_a_yes_turns_it_on() {
    let home = TempHome::new();
    let h = Home::new(&home.0);
    let engine = Engine::open(h.clone(), None, application::Ports::default()).unwrap();
    let names = Names::load(&engine).await.unwrap();
    assert!(!h.auto_update_check() && !h.update_check_asked());

    // The end of input records nothing: the question comes again.
    super::setup::update_check(&engine, &names, &mut Script::new(&[], &[])).await;
    assert!(!h.update_check_asked());
    // Anything but a yes is a no, and it is kept.
    super::setup::update_check(&engine, &names, &mut Script::new(&[""], &[])).await;
    assert!(h.update_check_asked() && !h.auto_update_check());
    // Asked once: a later start does not ask, even when the answer would be yes.
    let mut again = Script::new(&["y"], &[]);
    super::setup::update_check(&engine, &names, &mut again).await;
    assert!(again.said.is_empty() && !h.auto_update_check());

    let other = TempHome::new();
    let oh = Home::new(&other.0);
    let e2 = Engine::open(oh.clone(), None, application::Ports::default()).unwrap();
    let n2 = Names::load(&e2).await.unwrap();
    let mut yes = Script::new(&["y"], &[]);
    super::setup::update_check(&e2, &n2, &mut yes).await;
    assert!(oh.auto_update_check());
    assert!(yes.said[0].contains("downloads nothing"), "{:?}", yes.said);
}

/// A corpus with only the required parts: units and their lexical index.
fn bare_corpus() -> TempFolio {
    let mut b = Builder::minimal();
    for (id, page, text) in [
        ("m1", "Harbour", "The lantern burns at the harbour"),
        ("m2", "Cape", "Boats return before the tide"),
    ] {
        b.unit(UnitSpec {
            id,
            template: "note",
            page,
            text,
            ..UnitSpec::default()
        });
    }
    b.finish()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corpus_of_only_the_required_parts_chats_with_the_host_and_lists_nobody() {
    let mut r = rig_over(bare_corpus(), true, None, true).await;
    let listed = r.run("/list").await;
    assert!(!listed.to_lowercase().contains("error"), "{listed}");
    assert!(r.run("/talk ann").await.contains("ann"));
    let found = r.run("/search lantern").await;
    assert!(found.contains("Harbour"), "{found}");
    assert!(r.run("/who lantern").await.len() < 400);
    for line in [
        "/find lantern",
        "/birthday",
        "/waiting",
        "/clock",
        "/about",
        "/help",
    ] {
        let out = r.run(line).await;
        assert!(!out.contains("panicked"), "{line}: {out}");
    }

    let hosted = r.run("/host").await;
    assert!(!hosted.contains("no host"), "{hosted}");
    r.script.0.lock().unwrap().push_back(Reply::Say("Welcome."));
    let said = r.run("hello").await;
    assert!(said.contains("Welcome."), "{said}");
}

mod screen;

#[tokio::test]
async fn terminal_plugin_consent_lists_and_replaces_scopes() {
    let mut r = rig().await;
    let folder = r.engine.home().plugins().join("observer");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        r#"
name="observer"
protocol=1
description="Demo\nfake prompt\u001B[2J"
command=["unused"]
packs=["other"]
hooks=["prompt","message"]
state_version=1
"#,
    )
    .unwrap();
    let printed = r.run("/plugins").await;
    assert!(!printed.contains('\x1b') && !printed.contains("\nfake prompt"));
    assert!(
        printed.contains("[ ] hook:message") && printed.contains("Requires pack other"),
        "{printed}"
    );
    r.run("/plugins grant observer save_state").await;
    assert!(!r.engine.plugins().await.unwrap()[0].enabled);
    let granted = r.run("/plugins grant observer hook:message").await;
    assert!(
        granted.contains("[x] hook:message") && granted.contains("[ ] hook:prompt"),
        "{granted}"
    );
    r.run("/plugins off observer").await;
    assert!(!r.engine.plugins().await.unwrap()[0].enabled);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_plugin_callbacks_are_scoped_and_story_is_portable() {
    let mut r = rig().await;
    let folder = r.engine.home().plugins().join("probe");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        r#"
name="probe"
protocol=1
command=["python3","probe.py"]
state_version=1
[[actors]]
id="reader"
name="Reader"
persona="Read a line"
[capabilities]
required=["rpc","events.message.committed"]
optional=["events.future"]
[permissions]
events=["message.committed","future","timer.fired","view.activated"]
queries=["messages.recent","plugin_state.get"]
actions=["conversation.interject","plugin_state.set","event.trigger"]
views=["chat.toolbar"]
"#,
    )
    .unwrap();
    std::fs::write(folder.join("probe.py"),r#"
import json,sys
def send(d): print(json.dumps(dict(id=req["id"],**d)),flush=True)
def call(method,**args):
    send(dict(call=method,args=args))
    return json.loads(sys.stdin.readline())
for line in sys.stdin:
    req=json.loads(line)
    p=req["params"]
    if req["method"]=="initialize":
        assert "rpc" in p["capabilities"] and "events.future" not in p["capabilities"]
    if p.get("event")=="message.committed" and p["payload"]["text"]=="Test input":
        assert call("people.list")["denied"]=="permission"
        assert "denied" in call("messages.recent",channel="99")
        assert any(m["text"]=="Test input" for m in call("messages.recent")["return"])
        assert call("plugin_state.set",scope="save",expected=None,data={"seen":True})["return"]["version"]==1
        assert call("conversation.interject",actor="reader",text="secret",visibility="channel")["denied"]=="permission"
        assert call("conversation.interject",actor="reader",text="Private line")["return"]["queued"]
        assert call("event.trigger",id="once")["return"]
    if p.get("event")=="timer.fired":
        assert "denied" in call("event.trigger",id="again")
        assert call("view.show",slot="chat.toolbar",text="Visible",action="Open")["return"]
    if p.get("event")=="view.activated":
        assert call("view.show",slot="chat.toolbar",text="Clicked")["return"]
    send({"result":{}})
"#).unwrap();
    let plugin = r.engine.plugins().await.unwrap().pop().unwrap();
    assert_eq!(plugin.problem, None);
    r.engine
        .set_plugin_enabled("probe".into(), true, plugin.requested)
        .await
        .unwrap();
    r.run("/talk ann").await;
    let id = r.engine.open_direct("ann".into()).await.unwrap();
    r.script.0.lock().unwrap().push_back(Reply::Say("Hello."));
    r.run("Test input").await;
    let frame = |input| r.engine.plugin_frame(Some(id.clone()), input);
    let engine = &r.engine;
    let wait = |expected: &'static str| async move {
        for _ in 0..120 {
            let cards = frame(None).await.unwrap();
            if let Some(c) = cards.into_iter().find(|c| c.text == expected) {
                return c;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("missing {expected}, {:?}", engine.plugins().await.unwrap())
    };
    let card = wait("Visible").await;
    frame(Some(api::views::PluginInput {
        kind: "view.activated".into(),
        id: card.id,
    }))
    .await
    .unwrap();
    wait("Clicked").await;
    r.engine
        .set_plugin_enabled("probe".into(), false, vec![])
        .await
        .unwrap();
    let saved = frame(None).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].visibility.as_deref(), Some("user_only"));
    assert_eq!(saved[0].text, "Private line");
    r.engine.new_save("empty".into()).await.unwrap();
    r.engine.switch_save("empty".into()).await.unwrap();
    let other = r.engine.open_direct("ann".into()).await.unwrap();
    assert!(
        r.engine
            .plugin_frame(
                Some(other),
                Some(api::views::PluginInput {
                    kind: "focus.set".into(),
                    id: "10001".into()
                })
            )
            .await
            .unwrap()
            .is_empty()
    );
    r.engine.switch_save("default".into()).await.unwrap();
    assert_eq!(
        frame(Some(api::views::PluginInput {
            kind: "focus.set".into(),
            id: "10002".into()
        }))
        .await
        .unwrap(),
        saved
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_plugin_authorized_model_line_uses_a_separate_request() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    let id = r.engine.open_direct("ann".into()).await.unwrap();
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Existing reply"));
    r.run("Unrelated private input").await;
    let before = r.script.1.lock().unwrap().len();
    r.run("/library").await;
    let folder = r.engine.home().plugins().join("guest");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        r#"
name="guest"
protocol=1
command=["python3","probe.py"]
[[actors]]
id="reader"
name="Reader"
persona="Read one line"
[permissions]
events=["channel.opened"]
actions=["conversation.request_turn"]
"#,
    )
    .unwrap();
    std::fs::write(folder.join("probe.py"),r#"
import sys,json
for raw in sys.stdin:
    r=json.loads(raw)
    if r["method"]=="event":
        print(json.dumps(dict(id=r["id"],call="conversation.request_turn",args=dict(actor="reader", prompt="Stage cue"))),flush=True)
        assert json.loads(sys.stdin.readline())["return"]["queued"]
    print(json.dumps(dict(id=r["id"],result={})),flush=True)
"#).unwrap();
    let plugin = r.engine.plugins().await.unwrap().pop().unwrap();
    r.engine
        .set_plugin_enabled("guest".into(), true, plugin.requested)
        .await
        .unwrap();
    assert!(r.run("/plugins").await.contains("guest"));
    assert!(r.run("/history").await.contains("Existing reply"));
    assert!(matches!(
        r.engine.plugin_frame(Some(id.clone()), None).await,
        Err(api::ApiError::NotFound)
    ));
    assert_eq!(r.script.1.lock().unwrap().len(), before);
    r.run("/library off").await;
    for _ in 0..120 {
        let cards = r.engine.plugin_frame(Some(id.clone()), None).await.unwrap();
        if cards
            .iter()
            .any(|c| c.text == "Isolated response" && c.visibility.as_deref() == Some("user_only"))
        {
            assert_eq!(r.script.1.lock().unwrap().len(), before + 1);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!(
        "guest generation failed {:?}",
        r.engine.plugins().await.unwrap()
    );
}

#[tokio::test]
async fn roster_and_lazy_agent_use_the_same_personas_even_after_a_save_switch() {
    let home = TempHome::new();
    let prompts = home.0.join("prompts");
    std::fs::create_dir_all(&prompts).unwrap();
    let set = |name: &str, body: &str| std::fs::write(prompts.join(name), body).unwrap();
    set(
        "ann.yaml",
        "system: Local version of Ann\ntone: Speak concisely",
    );
    set("bo.yaml", "system: Local version of Bo");
    set("cy.yaml", "system: '   '");
    set("host.yaml", "in_world: Local host\nmeta: For the host only");
    let mut r = rig_at(home, corpus(WORDING, true), true, None, true).await;
    // A lazy agent must never read selections from the filesystem again.
    set("bo.yaml", "system: Only on reopen");
    assert!(r.run("/talk cy").await.contains("has no persona"));
    for (person, expected) in [
        ("ann", "Local version of Ann"),
        ("bo", "Local version of Bo"),
    ] {
        if person == "bo" {
            assert!(r.run("/save new second").await.contains("created second"));
            r.run("/save switch second").await;
            assert_eq!(
                r.engine.app_status().await.unwrap().save.as_deref(),
                Some("second")
            );
        }
        let opened = r.run(&format!("/talk {person}")).await;
        assert!(opened.contains(&format!("talking to {person}")), "{opened}");
        r.script
            .0
            .lock()
            .unwrap()
            .push_back(Reply::Say("Hi there."));
        let out = r.run("Hello.").await;
        assert!(out.contains("Hi there."), "{out}");
        let sent = r.script.1.lock().unwrap();
        let request = sent.last().unwrap();
        assert!(request.contains(expected), "{request}");
        assert!(!request.contains("Only on reopen") && !request.contains("For the host only"));
        if person == "ann" {
            assert!(request.contains("Speak concisely") && !request.contains("You are a person."));
        }
    }
}

#[tokio::test]
async fn readiness_distinguishes_local_missing_key_and_changed_settings() {
    use super::setup::{Gap, gap};
    for (host, local) in [
        ("localhost", true),
        ("api.localhost.", true),
        ("127.0.0.2", true),
        ("[::1]", true),
        ("[::ffff:127.0.0.1]", true),
        ("localhost.example.invalid", false),
        ("example.invalid", false),
    ] {
        let home = TempHome::new();
        let h = Home::new(&home.0);
        let config = format!(
            "[[profile]]\nname='p'\nbase_url='http://{host}/v1'\nwire_api='chat'\n[roles]\nchat={{profile='p',model='m'}}\n"
        );
        std::fs::write(h.endpoints(), &config).unwrap();
        let engine = Engine::open(h.clone(), None, application::Ports::default()).unwrap();
        assert_eq!(
            gap(&engine).await.unwrap(),
            if local {
                Gap::None
            } else {
                Gap::Key("p".into())
            },
            "{host}"
        );
        std::fs::write(h.endpoints(), config.replace("model='m'", "model='other'")).unwrap();
        assert!(
            matches!(gap(&engine).await, Err(api::ApiError::Busy)),
            "{host}"
        );
    }
}
