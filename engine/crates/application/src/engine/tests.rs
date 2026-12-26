use std::sync::Mutex;

use folio::fixture::{Builder, TempFolio, UnitSpec};

use super::*;
use crate::clock::FixedClock;
use api::endpoints::WireApi;
use api::port::Recorder;

mod endpoint_edits;
mod external_history;
mod interface;

static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn temp_home() -> Home {
    let dir = std::env::temp_dir().join(format!(
        "sermo-api-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Home::new(dir)
}

fn at(rfc: &str) -> Now {
    Now::utc(
        chrono::DateTime::parse_from_rfc3339(rfc)
            .unwrap()
            .timestamp_millis(),
    )
}

fn persona(b: &Builder, who: &str, slots: &[&str]) {
    for slot in slots {
        b.conn()
            .execute(
                "INSERT INTO prompts(subject, slot, body) VALUES (?1, ?2, 'text')",
                [who, slot],
            )
            .unwrap();
    }
}

const ALL: [&str; 3] = ["system", "tone", "capability"];

/// Three people: `amy` and `kal` have personas, `zed` has half of one.
fn fixture() -> TempFolio {
    fixture_with_images("img.example")
}

fn fixture_with_images(host: &str) -> TempFolio {
    let mut b = Builder::new()
        .manifest("user_placeholder", r#""<U>""#)
        .manifest("extensions", r#"{"catalog":{"version":1,"defaults":{"style":"plain"},"persons":{"amy":{"style":"bright"}}}}"#)
        .manifest(
            "wording",
            r#"{"user.you":"Doc","host.name":"Host","menu.app":"Dramatis",
                "cli.about.title":"Dramatis {version}","cli.banner":"dramatis {version} by {author}",
                "location.source.fixed":"Use DRAMATIS_HOME","custom":"Dramatis",
                "harness.rules":"agent instruction","tool.search":"tool description"}"#,
        )
        .manifest("template_shapes", r#"{"card":"profile","talk":"dialogue"}"#)
        .manifest("clock.year_offset", "1000")
        .manifest("source_url_pattern", r#""https://wiki.example/{page}""#)
        .manifest(
            "revision_url_pattern",
            r#""https://wiki.example/?oldid={revid}&p={page}""#,
        )
        .manifest("avatar_url_pattern", &format!(r#""https://{host}/{{page}}.png""#))
        .manifest(
            "player_avatar_url",
            &format!(r#""https://{host}/{{md5_1}}/player.png""#),
        )
        .manifest("host_avatar_url", &format!(r#""https://{host}/host.png""#));
    b.person("amy", Some("03-05"));
    b.person("kal", None);
    b.person("zed", None);
    b.cooccur("amy", "kal", 5).cooccur("amy", "zed", 2);
    b.unit(UnitSpec {
        id: "u-amy-card",
        template: "card",
        page: "Amy",
        text: "Amy leads the base.\nSecond line.",
        persons: &["amy"],
        ..UnitSpec::default()
    });
    b.unit(UnitSpec {
        id: "u-amy-talk",
        template: "talk",
        page: "Story 1",
        header: "Amy speaks to <U>",
        text: "Hello <U>, welcome to the lantern base",
        persons: &["amy"],
        span: Some(("Story 1", 10, 12)),
    });
    b.unit(UnitSpec {
        id: "u-story1-next",
        template: "talk",
        page: "Story 1",
        text: "Evening fell over camp",
        span: Some(("Story 1", 13, 13)),
        ..UnitSpec::default()
    });
    b.unit(UnitSpec {
        id: "u-kal-talk",
        template: "talk",
        page: "Story 2",
        text: "Kal studies the furnace carefully",
        persons: &["kal"],
        ..UnitSpec::default()
    });
    b.unit(UnitSpec {
        id: "u-zed-talk",
        template: "talk",
        page: "Story 3",
        text: "Zed guards the anvil gate",
        persons: &["zed"],
        ..UnitSpec::default()
    });
    // A second line each, so that the recommendation does not drop them as resting on one.
    b.unit(UnitSpec {
        id: "u-amy-ledger",
        template: "talk",
        page: "Story 4",
        text: "Amy keeps the ledger of the base, the stores, the rotas and every spare lantern \
               on the lower decks, and checks it twice a week",
        persons: &["amy"],
        ..UnitSpec::default()
    });
    b.unit(UnitSpec {
        id: "u-kal-night",
        template: "talk",
        page: "Story 5",
        text: "Kal tends the furnace every night",
        persons: &["kal"],
        ..UnitSpec::default()
    });
    persona(&b, "amy", &ALL);
    persona(&b, "kal", &ALL);
    persona(&b, "zed", &["tone", "capability"]);
    b.conn()
        .execute(
            "INSERT INTO prompts(subject, slot, body) VALUES ('host', 'coldstart', ?1)",
            [r#"[{"person_id":"amy","reason":"Knows <U> well"},{"person_id":"zed","reason":"Guards"}]"#],
        )
        .unwrap();
    b.finish()
}

#[derive(Default)]
struct Spy {
    calls: Mutex<Vec<String>>,
    endpoints: Mutex<Endpoints>,
    reject_endpoints: AtomicBool,
    /// Pretend a reply is being written.
    busy: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl AgentPort for Spy {
    async fn send_message(
        &self,
        c: ChannelId,
        t: String,
        _: Option<ImagePart>,
        r: Option<MessageId>,
    ) -> ApiResult<MessageId> {
        let reply = r.map_or(String::new(), |r| format!(" reply {}", r.0));
        self.calls
            .lock()
            .unwrap()
            .push(format!("send {} {t}{reply}", c.0));
        Ok(MessageId("1".into()))
    }
    async fn forward(&self, m: MessageId, to: ForwardTo) -> ApiResult<ChannelId> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("forward {} {to:?}", m.0));
        Ok(ChannelId("1".into()))
    }
    async fn rewind(&self, c: ChannelId, m: MessageId) -> ApiResult<String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("rewind {} {}", c.0, m.0));
        Ok("again".into())
    }
    async fn delete_message(&self, c: ChannelId, m: MessageId) -> ApiResult<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete {} {}", c.0, m.0));
        Ok(())
    }
    async fn regenerate(&self, c: ChannelId, m: MessageId) -> ApiResult<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("regenerate {} {}", c.0, m.0));
        Ok(())
    }
    async fn wrapup(&self, c: ChannelId) -> ApiResult<()> {
        self.calls.lock().unwrap().push(format!("wrapup {}", c.0));
        Ok(())
    }
    async fn presence(&self, _: bool) -> ApiResult<()> {
        self.calls.lock().unwrap().push("presence".into());
        Ok(())
    }
    async fn group_opened(&self, c: ChannelId, by: Option<PersonId>, p: String) -> ApiResult<()> {
        let by = by.map_or("host".to_string(), |b| b.0);
        self.calls
            .lock()
            .unwrap()
            .push(format!("group {} {by} {p}", c.0));
        Ok(())
    }
    async fn members_changed(
        &self,
        c: ChannelId,
        joined: Vec<PersonId>,
        left: Vec<PersonId>,
    ) -> ApiResult<()> {
        let names = |v: Vec<PersonId>| v.into_iter().map(|p| p.0).collect::<Vec<_>>().join(",");
        self.calls.lock().unwrap().push(format!(
            "members {} +{} -{}",
            c.0,
            names(joined),
            names(left)
        ));
        Ok(())
    }
    async fn group_changed(&self, c: ChannelId, what: api::port::GroupChange) -> ApiResult<()> {
        // A real agent can wait for the group's channel lock here.
        tokio::task::yield_now().await;
        self.calls
            .lock()
            .unwrap()
            .push(format!("changed {} {what:?}", c.0));
        Ok(())
    }
    async fn found_opened(&self, c: ChannelId, by: Option<PersonId>, t: String) -> ApiResult<()> {
        let by = by.map_or("host".to_string(), |b| b.0);
        self.calls
            .lock()
            .unwrap()
            .push(format!("found {} {by} {t}", c.0));
        Ok(())
    }
    async fn on_event(&self) -> ApiResult<()> {
        self.calls.lock().unwrap().push("event".into());
        Ok(())
    }
    async fn end_away(&self) -> ApiResult<()> {
        self.calls.lock().unwrap().push("end_away".into());
        Ok(())
    }
    async fn on_rename(&self) -> ApiResult<()> {
        self.calls.lock().unwrap().push("rename".into());
        Ok(())
    }
    fn set_endpoints(&self, next: api::port::EndpointSelection) -> ApiResult<()> {
        if self.reject_endpoints.load(Ordering::Relaxed) {
            return Err(ApiError::Busy);
        }
        self.endpoints.lock().unwrap().clone_from(next.config());
        Ok(())
    }
    fn idle(&self) -> bool {
        !self.busy.load(Ordering::Relaxed)
    }
    fn pause(&self) -> api::ApiResult<api::port::AgentPause> {
        self.idle()
            .then(|| api::port::AgentPause::new(|| {}))
            .ok_or(api::ApiError::Busy)
    }
    fn switch_world(&self, path: &std::path::Path, key: Option<&str>) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let locked = if key.is_some() { " locked" } else { "" };
        self.calls
            .lock()
            .unwrap()
            .push(format!("world {name}{locked}"));
    }
}

struct Net(Option<Vec<u8>>, Mutex<u32>);

#[async_trait]
impl NetPort for Net {
    async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
        *self.1.lock().unwrap() += 1;
        self.0
            .clone()
            .map(Some)
            .ok_or_else(|| "offline".to_string())
    }
    async fn reachable(&self, _: &str) -> bool {
        self.0.is_some()
    }
}

struct Rig {
    engine: Engine,
    spy: Arc<Spy>,
    events: Arc<Recorder>,
    _folio: TempFolio,
}

fn rig_with(net: Arc<dyn NetPort>) -> Rig {
    rig_full(net, "")
}

fn rig_full(net: Arc<dyn NetPort>, params: &str) -> Rig {
    rig_over(fixture(), net, params)
}

fn rig_over(folio: TempFolio, net: Arc<dyn NetPort>, params: &str) -> Rig {
    let home = temp_home();
    home.create().unwrap();
    // A home with a save to open, as a first run leaves it after the user picks one.
    drop(world::World::open(home.save_path("default")).unwrap());
    std::fs::write(home.params(), params).unwrap();
    let spy = Arc::new(Spy::default());
    let events = Arc::new(Recorder::default());
    let ports = Ports {
        agent: spy.clone(),
        plugins: Arc::new(plugin::Host::new(
            home.plugins(),
            Some(home.logs()),
            api::VERSION,
        )),
        sink: events.clone(),
        net,
        clock: Arc::new(FixedClock(at("2026-03-05T12:00:00+00:00"))),
        ..Ports::default()
    };
    let engine = Engine::open(home, Some(folio.path().to_path_buf()), ports).unwrap();
    // Tests inspect commands issued after startup.
    spy.calls.lock().unwrap().clear();
    Rig {
        engine,
        spy,
        events,
        _folio: folio,
    }
}

fn rig() -> Rig {
    rig_with(Arc::new(Offline))
}

fn profile(name: &str) -> Profile {
    Profile {
        name: name.into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        wire_api: WireApi::Chat,
        models: Vec::new(),
    }
}

fn chat_role(profile: &str) -> Role {
    Role {
        profile: profile.into(),
        model: "m".into(),
        reasoning: None,
    }
}

fn id(s: &str) -> PersonId {
    PersonId(s.into())
}

async fn name_user(e: &Engine, name: &str) {
    let mut s = e.settings().await.unwrap();
    s.user_name = Some(name.into());
    Api::update_settings(e, s).await.unwrap();
}

#[tokio::test]
async fn status_clock_and_wording() {
    let r = rig();
    let e = &r.engine;
    let s = e.app_status().await.unwrap();
    assert_eq!(s.form, AppForm::Library);
    assert!(s.needs_setup);
    assert!(matches!(s.corpus, CorpusState::Loaded { .. }));

    e.add_profile(profile("p")).await.unwrap();
    e.set_role(RoleKind::Chat, Some(chat_role("p")))
        .await
        .unwrap();
    assert_eq!(e.app_status().await.unwrap().form, AppForm::Full);
    // No network: back to the library.
    e.online.store(false, Ordering::Relaxed);
    assert_eq!(e.app_status().await.unwrap().form, AppForm::Library);

    let c = Api::clock(e).await.unwrap();
    assert_eq!(
        (c.in_world.year, c.in_world.month, c.in_world.day),
        (1026, 3, 5)
    );
    assert_eq!(c.local_time, "12:00");
    let w = e.wording().await.unwrap();
    assert_eq!(w.entries["host.name"], "Host");
    assert_eq!(w.entries["menu.app"], "Sermo");
    assert_eq!(w.entries["cli.about.title"], "Sermo {version}");
    assert_eq!(w.entries["cli.banner"], "Sermo {version} by {author}");
    assert_eq!(w.entries["location.source.fixed"], "Use SERMO_HOME");
    assert_eq!(w.entries["custom"], "Dramatis");
    assert_eq!(
        e.corpus.as_ref().unwrap().manifest.wording["menu.app"],
        "Dramatis"
    );
}

#[tokio::test]
async fn interface_language_is_the_homes_and_applies_at_once() {
    let r = rig();
    let e = &r.engine;
    assert_eq!(
        e.interface_language().await.unwrap(),
        InterfaceLanguage::Corpus
    );
    assert_eq!(e.wording().await.unwrap().entries["user.you"], "Doc");
    e.set_interface_language(InterfaceLanguage::English)
        .await
        .unwrap();
    // Built-in defaults take over; the corpus's names stay.
    let w = e.wording().await.unwrap();
    assert!(!w.entries.contains_key("user.you"));
    assert_eq!(w.entries["host.name"], "Host");
    assert_eq!(
        e.home.interface_language(),
        Some(InterfaceLanguage::English)
    );
    e.set_interface_language(InterfaceLanguage::Corpus)
        .await
        .unwrap();
    assert_eq!(e.wording().await.unwrap().entries["user.you"], "Doc");
}

#[test]
fn english_keeps_names_and_gender_labels() {
    let all: BTreeMap<String, String> = [
        ("host.name", "H"),
        ("org.name", "O"),
        ("user.title", "Mx {name}"),
        ("lang.corpus", "L"),
        ("gender.facet", "g"),
        ("harness.x", "m"),
        ("tool.search", "t"),
        ("nav.chats", "c"),
        ("host.role", "r"),
        ("locale", "z"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let kept: Vec<_> = interface_entries(&all, InterfaceLanguage::English)
        .into_keys()
        .collect();
    assert_eq!(
        kept,
        [
            "gender.facet",
            "host.name",
            "lang.corpus",
            "org.name",
            "user.title"
        ]
    );
}

#[tokio::test]
async fn missing_and_refused_corpora_are_states_not_failures() {
    let home = temp_home();
    let e = Engine::open(home.clone(), None, Ports::default()).unwrap();
    assert_eq!(e.app_status().await.unwrap().corpus, CorpusState::Missing);
    assert_eq!(e.roster().await.unwrap(), Roster::default());
    assert_eq!(
        e.search_corpus("x".into(), vec![], vec![]).await,
        Err(ApiError::NotFound)
    );

    let bad = Builder::new().manifest("format_version", "99").finish();
    let e = Engine::open(
        home.clone(),
        Some(bad.path().to_path_buf()),
        Ports::default(),
    )
    .unwrap();
    assert_eq!(
        e.app_status().await.unwrap().corpus,
        CorpusState::UnsupportedVersion { format_version: 99 }
    );
    let needy = Builder::new()
        .manifest("requires", r#"["time_travel"]"#)
        .finish();
    let e = Engine::open(home, Some(needy.path().to_path_buf()), Ports::default()).unwrap();
    assert!(matches!(
        e.app_status().await.unwrap().corpus,
        CorpusState::MissingRequirement { .. }
    ));
}

#[tokio::test]
async fn the_user_name_replaces_the_placeholder_everywhere_corpus_text_shows() {
    let r = rig();
    let e = &r.engine;
    let hit = |res: &SearchResults| {
        res.hits
            .iter()
            .find(|h| h.citation.chunk_id == "u-amy-talk")
            .unwrap()
            .clone()
    };

    // No name yet: the pack's word for "you".
    let found = e
        .search_corpus("lantern".into(), vec![], vec![])
        .await
        .unwrap();
    let p = hit(&found);
    assert_eq!(p.text, "Hello Doc, welcome to the lantern base");
    assert_eq!(p.header, "Amy speaks to Doc");
    assert_eq!(e.coldstart().await.unwrap()[0].reason, "Knows Doc well");

    name_user(e, "Ada").await;
    let p = hit(&e
        .search_corpus("lantern".into(), vec![], vec![])
        .await
        .unwrap());
    assert_eq!(p.text, "Hello Ada, welcome to the lantern base");
    let cited = e.resolve_citation(p.citation.clone()).await.unwrap();
    assert_eq!(cited.passage.unwrap().header, "Amy speaks to Ada");
    let people = e.find_people("lantern".into()).await.unwrap();
    assert!(people[0].reason.contains("Ada"), "{:?}", people[0].reason);
    assert_eq!(e.coldstart().await.unwrap()[0].reason, "Knows Ada well");

    // The corpus itself is never written.
    let raw: String = e
        .corpus()
        .unwrap()
        .with_folio(|f| Ok(f.unit_by_id("u-amy-talk")?.unwrap().text))
        .unwrap();
    assert!(raw.contains("<U>"));
    // A rename rolls every session over.
    assert!(r.spy.calls.lock().unwrap().contains(&"rename".to_string()));
}

#[tokio::test]
async fn citations_resolve_in_three_levels() {
    let r = rig();
    let e = &r.engine;
    let current = Citation {
        page: "Story 1".into(),
        revid: 1,
        span_from: 10,
        span_to: 12,
        chunk_id: "u-amy-talk".into(),
    };
    let v = e.resolve_citation(current.clone()).await.unwrap();
    assert_eq!(v.status, CitationStatus::Current);
    assert_eq!(
        v.source_url.as_deref(),
        Some("https://wiki.example/Story_1")
    );

    // The page changed: the id is gone, the span still overlaps.
    let moved = Citation {
        chunk_id: "old-hash".into(),
        span_from: 11,
        span_to: 20,
        ..current.clone()
    };
    let v = e.resolve_citation(moved).await.unwrap();
    assert_eq!(v.status, CitationStatus::Updated);
    assert_eq!(v.passage.unwrap().citation.chunk_id, "u-amy-talk");

    let gone = Citation {
        chunk_id: "old-hash".into(),
        span_from: 500,
        span_to: 510,
        ..current
    };
    let v = e.resolve_citation(gone).await.unwrap();
    assert_eq!(v.status, CitationStatus::Gone);
    assert!(v.passage.is_none());
    assert_eq!(
        v.revision_url.as_deref(),
        Some("https://wiki.example/?oldid=1&p=Story_1")
    );
}

#[tokio::test]
async fn endpoints_round_trip_through_the_file_and_the_keychain() {
    let r = rig();
    let e = &r.engine;
    assert!(!e.endpoints().await.unwrap().presets.is_empty());
    e.add_profile(profile("a")).await.unwrap();
    assert_eq!(
        e.add_profile(profile("a")).await,
        Err(ApiError::Invalid {
            field: "name".into()
        })
    );
    e.set_key("a".into(), "sk-secret".into()).await.unwrap();
    assert_eq!(
        e.set_key("nope".into(), "k".into()).await,
        Err(ApiError::NotFound)
    );
    e.set_role(RoleKind::Chat, Some(chat_role("a")))
        .await
        .unwrap();
    e.set_role(RoleKind::Tts, Some(chat_role("a")))
        .await
        .unwrap();
    e.set_role(RoleKind::Host, Some(chat_role("a")))
        .await
        .unwrap();

    let view = e.endpoints().await.unwrap();
    assert!(view.profiles[0].has_key);
    assert!(!serde_json::to_string(&view).unwrap().contains("sk-secret"));
    let file = std::fs::read_to_string(e.home.endpoints()).unwrap();
    assert!(!file.contains("sk-secret"));
    assert_eq!(
        Endpoints::from_toml(&file)
            .unwrap()
            .roles
            .map(RolesView::from),
        view.roles
    );

    // A profile in use cannot be removed; renaming moves roles and key along.
    assert_eq!(
        e.remove_profile("a".into()).await,
        Err(ApiError::Invalid {
            field: "profile".into()
        })
    );
    e.update_profile("a".into(), profile("b")).await.unwrap();
    let view = e.endpoints().await.unwrap();
    assert_eq!(view.roles.as_ref().unwrap().chat.profile, "b");
    assert_eq!(
        view.roles.as_ref().unwrap().host.as_ref().unwrap().profile,
        "b"
    );
    assert!(view.profiles[0].has_key && !r.engine.ports.keys.has("a"));

    e.set_role(RoleKind::Tts, None).await.unwrap();
    e.set_role(RoleKind::Host, None).await.unwrap();
    assert!(e.endpoints().await.unwrap().roles.unwrap().host.is_none());
    assert_eq!(
        e.set_role(RoleKind::Chat, None).await,
        Err(ApiError::Invalid {
            field: "role".into()
        })
    );
    assert_eq!(
        e.set_role(RoleKind::Chat, Some(chat_role("zz"))).await,
        Err(ApiError::Invalid {
            field: "profile".into()
        })
    );

    // A fresh engine over the same home reads the same state back.
    let again = Engine::open(e.home.clone(), None, Ports::default()).unwrap();
    assert_eq!(
        again.endpoints().await.unwrap().roles,
        e.endpoints().await.unwrap().roles
    );

    // Model listing and voices sit behind the adapter until the client is wired.
    assert_eq!(
        e.fetch_models("b".into()).await,
        Err(ApiError::NotImplemented)
    );
    assert_eq!(e.fetch_models("zz".into()).await, Err(ApiError::NotFound));
    assert_eq!(e.tts_voices().await.unwrap(), Vec::<String>::new());
}

#[tokio::test]
async fn people_without_a_persona_are_visible_but_cannot_be_reached() {
    let r = rig();
    let e = &r.engine;
    e.add_profile(profile("p")).await.unwrap();
    e.set_role(RoleKind::Chat, Some(chat_role("p")))
        .await
        .unwrap();

    let roster = e.roster().await.unwrap();
    let rows: Vec<&RosterRow> = roster.groups.iter().flat_map(|g| &g.rows).collect();
    let flag = |who: &str| {
        rows.iter()
            .find(|r| r.person.id.0 == who)
            .unwrap()
            .has_persona
    };
    assert!(flag("amy") && flag("kal") && !flag("zed"));
    assert!(!e.person_page(id("zed")).await.unwrap().has_persona);
    assert!(e.person_page(id("amy")).await.unwrap().has_persona);

    let none = ApiError::NoPersona { person: id("zed") };
    assert_eq!(e.open_direct(id("zed")).await, Err(none.clone()));
    assert_eq!(
        e.forward(MessageId("1".into()), ForwardTo::Person { id: id("zed") })
            .await,
        Err(ApiError::NotFound)
    );
    assert_eq!(
        e.create_group(vec![id("amy"), id("zed")], None).await,
        Err(none.clone())
    );
    assert_eq!(
        e.set_mode(Target::Person { id: id("zed") }, Mode::Enabled)
            .await,
        Err(none)
    );
    // Freezing or disabling someone is harmless.
    e.set_mode(Target::Person { id: id("zed") }, Mode::Disabled)
        .await
        .unwrap();

    // Retrieval offers only people who can answer; so does the first-run card.
    let found = e.find_people("anvil gate".into()).await.unwrap();
    assert!(found.iter().all(|c| c.person.id.0 != "zed"));
    let cold: Vec<_> = e
        .coldstart()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.person.id.0)
        .collect();
    assert_eq!(cold, ["amy"]);
    assert!(
        e.find_people("furnace".into())
            .await
            .unwrap()
            .iter()
            .any(|c| c.person.id.0 == "kal")
    );

    // Chatting with someone who can be reached goes to the agent.
    let ch = e.open_direct(id("amy")).await.unwrap();
    e.send_message(ch.clone(), "hi".into(), None, None)
        .await
        .unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("send {} hi", ch.0)
    );
    e.wrapup(ch.clone()).await.unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("wrapup {}", ch.0)
    );
    // Taking a message back goes to the agent and returns its text.
    let text = e.rewind(ch.clone(), MessageId("7".into())).await.unwrap();
    assert_eq!(text, "again");
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("rewind {} 7", ch.0)
    );
    // Deleting a message and writing a reply again go to the agent too.
    e.delete_message(ch.clone(), MessageId("7".into()))
        .await
        .unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("delete {} 7", ch.0)
    );
    e.regenerate(ch.clone(), MessageId("8".into()))
        .await
        .unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("regenerate {} 8", ch.0)
    );
}

#[tokio::test]
async fn no_chat_role_means_no_model_commands() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    assert_eq!(
        e.send_message(ch.clone(), "hi".into(), None, None).await,
        Err(ApiError::NoEndpoint)
    );
    assert_eq!(e.wrapup(ch).await, Err(ApiError::NoEndpoint));
    assert_eq!(
        e.send_message(ChannelId("1".into()), " ".into(), None, None)
            .await,
        Err(ApiError::Invalid {
            field: "text".into()
        })
    );
}

#[tokio::test]
async fn roster_groups_by_contact_and_collapses_the_disabled() {
    let r = rig();
    let e = &r.engine;
    e.set_mode(Target::Person { id: id("zed") }, Mode::Disabled)
        .await
        .unwrap();
    e.set_mode(Target::Person { id: id("amy") }, Mode::Enabled)
        .await
        .unwrap();
    // Talking to kal makes him a contact.
    let ch = e.open_direct(id("kal")).await.unwrap();
    {
        let w = e.w();
        world::message::append(
            &w,
            convert::world_channel(&ch).unwrap(),
            &world::Actor::User,
            "hello",
            None,
            None,
            e.now().ms,
        )
        .unwrap();
    }
    let roster = e.roster().await.unwrap();
    assert_eq!((roster.total, roster.enabled), (3, 1));
    let bands: Vec<RosterBand> = roster.groups.iter().map(|g| g.band).collect();
    assert_eq!(
        bands,
        [
            RosterBand::Acquainted,
            RosterBand::NeverTalked,
            RosterBand::Disabled
        ]
    );
    let never = &roster.groups[1].rows;
    assert_eq!(never[0].person.id.0, "amy");
    // Talked is about contact, not the band: the disabled never talked here are not marked.
    assert!(roster.groups[0].rows[0].talked && !never[0].talked);
    assert!(!roster.groups[2].rows[0].talked);
    // Companions never include the disabled.
    assert!(never[0].companions.iter().all(|c| c.id.0 != "zed"));
    assert_eq!(never[0].companions[0].id.0, "kal");
    let page = e.person_page(id("kal")).await.unwrap();
    assert_eq!(page.channel, Some(ch));
    assert_eq!(page.trust, 100);
    assert_eq!(page.summary, None);
    assert_eq!(
        e.person_page(id("amy")).await.unwrap().summary.as_deref(),
        Some("Amy leads the base.")
    );
}

#[tokio::test]
async fn channels_history_groups_and_read_marks() {
    let r = rig();
    let e = &r.engine;
    let host = e.host_channel().await.unwrap();
    let direct = e.open_direct(id("amy")).await.unwrap();
    assert_eq!(e.open_direct(id("amy")).await.unwrap(), direct);
    // An empty direct channel is not a conversation yet; the host's own always is.
    let list = e.channels().await.unwrap();
    // The host's channel and the pinned favorites, and nothing else yet.
    assert_eq!(list.len(), 2);
    assert!(list.iter().any(|c| c.kind == ChannelKind::Host));
    assert!(list.iter().any(|c| c.kind == ChannelKind::Favorites));

    let first = {
        let w = e.w();
        let ch = convert::world_channel(&direct).unwrap();
        let a =
            world::message::append(&w, ch, &world::Actor::User, "one", None, None, 1_000).unwrap();
        world::message::append(
            &w,
            ch,
            &world::Actor::Person("amy".into()),
            "two",
            None,
            Some(&serde_json::json!({"forwarded_from": "host", "confidence": "low"})),
            2_000,
        )
        .unwrap();
        a
    };
    let msgs = e.history(direct.clone(), None, 10).await.unwrap();
    assert_eq!(
        msgs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(
        msgs[1].forwarded_from == Some(Author::Host) && msgs[1].confidence == Some(Confidence::Low)
    );
    let older = e
        .history(direct.clone(), Some(msgs[1].id.clone()), 10)
        .await
        .unwrap();
    assert_eq!(older.len(), 1);
    e.mark_read(direct.clone(), convert::message_id(first))
        .await
        .unwrap();
    assert_eq!(
        e.history(ChannelId("9999".into()), None, 5).await,
        Err(ApiError::NotFound)
    );

    let group = e
        .create_group(vec![id("amy"), id("kal")], Some(" plans ".into()))
        .await
        .unwrap();
    assert_eq!(
        e.create_group(vec![], None).await,
        Err(ApiError::Invalid {
            field: "members".into()
        })
    );
    e.set_mode(Target::Channel { id: group.clone() }, Mode::Enabled)
        .await
        .unwrap();
    e.delete_group(group.clone()).await.unwrap();
    assert_eq!(
        e.delete_group(direct).await,
        Err(ApiError::Invalid {
            field: "channel".into()
        })
    );
    let kinds: Vec<ChannelKind> = e.channels().await.unwrap().iter().map(|c| c.kind).collect();
    assert!(!kinds.contains(&ChannelKind::Group));
    assert_ne!(host, group);
    assert!(!r.events.take().is_empty());
}

#[tokio::test]
async fn facts_edit_delete_and_restore() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let made = {
        let w = e.w();
        world::fact::write(
            &w,
            &world::fact::NewFact::new(
                world::Actor::User,
                world::fact::Audience::Participants(convert::world_channel(&ch).unwrap()),
                world::FactKind::Fact,
                "Likes tea.",
            ),
            1,
        )
        .unwrap()
        .id()
    };
    let fid = convert::fact_id(made);
    let list = e.facts(FactFilter::default()).await.unwrap();
    assert_eq!((list.total, list.deleted), (1, 0));
    assert!(
        matches!(&list.items[0].audience, Audience::Participants { persons, .. } if persons[0].id.0 == "amy")
    );

    let edited = e
        .edit_fact(fid.clone(), "Likes green tea.".into())
        .await
        .unwrap();
    assert_ne!(edited, fid);
    e.delete_fact(edited.clone()).await.unwrap();
    let deleted = e
        .facts(FactFilter {
            scope: FactScope::Deleted,
            ..FactFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(deleted.items.len(), 2);
    e.restore_fact(edited).await.unwrap();
    assert_eq!(e.facts(FactFilter::default()).await.unwrap().total, 1);
}

#[tokio::test]
async fn the_user_settles_a_plan_and_only_a_plan() {
    let r = rig();
    let e = &r.engine;
    let now = e.now();
    let person = world::PersonId::from("ann");
    let ch = world::channel::direct(&e.w(), &person).unwrap();
    let write = |new: world::fact::NewFact| world::fact::write(&e.w(), &new, now.ms).unwrap().id();
    let aud = world::fact::Audience::Participants(ch);
    let plan = write(world::fact::NewFact::plan(
        world::Actor::Person(person.clone()),
        aud.clone(),
        world::Owner::User,
        now.ms - 1000,
        "send the form",
    ));
    let note = write(world::fact::NewFact::new(
        world::Actor::Person(person.clone()),
        aud,
        world::FactKind::Fact,
        "likes tea",
    ));
    let trust = || world::bond::user_bond(&e.w(), &person).unwrap().trust_exact;
    let before = trust();

    assert!(matches!(
        e.settle_plan(convert::fact_id(note), PlanMark::Done).await,
        Err(ApiError::Invalid { .. })
    ));
    e.settle_plan(convert::fact_id(plan), PlanMark::Done)
        .await
        .unwrap();
    let listed = e.facts(FactFilter::default()).await.unwrap().items;
    let view = listed.iter().find(|f| f.kind == FactKind::Plan).unwrap();
    assert_eq!(
        (view.outcome, view.owner, view.delivered),
        (Some(FactOutcome::Done), Some(FactOwner::User), true)
    );
    assert!(trust() > before, "a finished plan is a kept promise");
    assert!(world::fact::due_plans(&e.w(), now.ms).unwrap().is_empty());
    assert!(matches!(
        e.settle_plan(FactId("999".into()), PlanMark::Done).await,
        Err(ApiError::NotFound)
    ));
}

#[tokio::test]
async fn digest_and_presence_are_data_plus_one_background_call() {
    let r = rig();
    let e = &r.engine;
    // 2026-03-05 is amy's birthday: she is waiting, with a channel to click through to,
    // because the user has talked to her.
    let ch = e.open_direct(id("amy")).await.unwrap();
    {
        let w = e.w();
        world::message::append(
            &w,
            convert::world_channel(&ch).unwrap(),
            &world::Actor::User,
            "hello",
            None,
            None,
            e.now().ms,
        )
        .unwrap();
    }
    let d = e.digest().await.unwrap();
    assert_eq!(d.items.len(), 1);
    assert_eq!(d.items[0].activity, Activity::Birthday);
    assert_eq!(d.items[0].person.id.0, "amy");
    let p = e.presence().await.unwrap();
    assert_eq!(p, d);
    assert_eq!(r.spy.calls.lock().unwrap().as_slice(), ["presence"]);
    // Disabled people never wait.
    e.set_mode(Target::Person { id: id("amy") }, Mode::Disabled)
        .await
        .unwrap();
    assert!(e.digest().await.unwrap().items.is_empty());
}

#[tokio::test]
async fn settings_quota_and_voice_round_trip() {
    let r = rig();
    let e = &r.engine;
    let mut s = e.settings().await.unwrap();
    assert!(s.notifications && s.quiet_hours.is_some());
    s.user_name = Some("Ada".into());
    s.birthday = Some(MonthDay { month: 2, day: 29 });
    s.quiet_hours = None;
    s.notifications = false;
    e.update_settings(s.clone()).await.unwrap();
    assert_eq!(e.settings().await.unwrap(), s);
    assert!(!e.app_status().await.unwrap().needs_setup);
    assert!(!e.may_notify().unwrap());

    s.quiet_hours = Some(QuietHours {
        from: "25:00".into(),
        to: "07:00".into(),
    });
    assert_eq!(
        e.update_settings(s.clone()).await,
        Err(ApiError::Invalid {
            field: "quiet_hours".into()
        })
    );
    // A time without its leading zero is read, and stored in the one form.
    s.quiet_hours = Some(QuietHours {
        from: "9:05".into(),
        to: "10\u{ff1a}30".into(),
    });
    e.update_settings(s.clone()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().quiet_hours,
        Some(QuietHours {
            from: "09:05".into(),
            to: "10:30".into(),
        })
    );
    s.quiet_hours = Some(QuietHours {
        from: "12:00".into(),
        to: "13:00".into(),
    });
    s.notifications = true;
    e.update_settings(s).await.unwrap();
    assert!(!e.may_notify().unwrap(), "inside quiet hours at noon");

    e.set_tier(Tier::High).await.unwrap();
    let q = e.quota().await.unwrap();
    assert_eq!(q.tier, Tier::High);
    assert_eq!(q.band, QuotaBand::Open);

    e.set_voice(id("amy"), Some(" alloy ".into()))
        .await
        .unwrap();
    assert_eq!(
        e.person_page(id("amy")).await.unwrap().voice.as_deref(),
        Some("alloy")
    );
    e.set_voice(id("amy"), None).await.unwrap();
    assert_eq!(e.person_page(id("amy")).await.unwrap().voice, None);
}

#[tokio::test]
async fn notifications_pass_when_on_and_outside_quiet_hours() {
    let r = rig();
    let e = &r.engine;
    // Fresh home at noon: the switch defaults on and the default quiet hours are overnight.
    assert!(e.may_notify().unwrap());

    let mut s = e.settings().await.unwrap();
    let mut set = |quiet: Option<(&str, &str)>, on: bool| {
        s.quiet_hours = quiet.map(|(from, to)| QuietHours {
            from: from.into(),
            to: to.into(),
        });
        s.notifications = on;
        s.clone()
    };
    // Quiet hours off entirely: only the switch matters.
    e.update_settings(set(None, true)).await.unwrap();
    assert!(e.may_notify().unwrap());
    e.update_settings(set(None, false)).await.unwrap();
    assert!(!e.may_notify().unwrap());
    // The window is [from, to): noon is outside one that ends at noon, inside one that
    // starts at noon, and inside one that spans midnight through the afternoon.
    e.update_settings(set(Some(("10:00", "12:00")), true))
        .await
        .unwrap();
    assert!(e.may_notify().unwrap());
    e.update_settings(set(Some(("12:00", "13:00")), true))
        .await
        .unwrap();
    assert!(!e.may_notify().unwrap());
    e.update_settings(set(Some(("22:00", "13:00")), true))
        .await
        .unwrap();
    assert!(!e.may_notify().unwrap());
    // Off beats a window that does not cover now.
    e.update_settings(set(Some(("22:00", "07:00")), false))
        .await
        .unwrap();
    assert!(!e.may_notify().unwrap());
}

#[tokio::test]
async fn away_silences_notifications_and_turning_it_off_goes_through_the_agent() {
    let r = rig();
    let e = &r.engine;
    assert!(!e.away().await.unwrap());
    assert!(e.may_notify().unwrap());
    e.set_away(true).await.unwrap();
    assert!(e.away().await.unwrap());
    assert!(!e.may_notify().unwrap(), "no notification while away");
    assert!(r.events.0.lock().unwrap().iter().any(|ev| matches!(
        ev,
        api::port::Event::AwayChanged(a) if a.away && !a.by_message
    )));
    // Turning it on twice is one change; turning it off is the agent's to settle.
    e.set_away(true).await.unwrap();
    e.set_away(false).await.unwrap();
    assert_eq!(r.spy.calls.lock().unwrap().last().unwrap(), "end_away");
}

#[tokio::test]
async fn the_tier_sets_how_many_visits_a_day() {
    let r = rig();
    let e = &r.engine;
    e.set_tier(Tier::Ultra).await.unwrap();
    assert_eq!(e.quota().await.unwrap().visits_per_day, 10);
    e.set_tier(Tier::Low).await.unwrap();
    assert_eq!(e.quota().await.unwrap().visits_per_day, 2);
}

#[tokio::test]
async fn avatars_are_fetched_once_and_degrade_offline() {
    let png = media::base64_decode(PNG_1X1).unwrap();
    let net = Arc::new(Net(Some(png.clone()), Mutex::new(0)));
    let r = rig_with(net.clone());
    let a = r.engine.avatar(id("amy")).await.unwrap().unwrap();
    assert_eq!(std::fs::read(&a.path).unwrap(), png);
    assert!(a.path.contains("media"));
    assert_eq!(r.engine.avatar(id("amy")).await.unwrap().unwrap(), a);
    assert_eq!(*net.1.lock().unwrap(), 1, "the second call is a cache hit");
    assert_eq!(r.engine.avatar(id("nobody")).await, Err(ApiError::NotFound));

    // An error page served as 200 is not an avatar; no network is no avatar.
    let page = Arc::new(Net(Some(b"<html>".to_vec()), Mutex::new(0)));
    assert_eq!(rig_with(page).engine.avatar(id("amy")).await.unwrap(), None);
    assert_eq!(rig().engine.avatar(id("amy")).await.unwrap(), None);
}

#[tokio::test]
async fn portrait_overrides_are_scoped_by_person_version_and_crop() {
    fn images(version: u16) -> TempFolio {
        let ext = serde_json::json!({"sermo-avatars": {
            "version": version, "defaults": {}, "persons": {
                "amy": {"url": "https://cdn.example/card.png", "crop": [0, 0, 1]},
                "kal": {"url": "https://cdn.example/kal.png"},
                "bad": {"url": "https://cdn.example/card.png", "crop": [0, 0, 0]},
                "unsafe": {"url": "file:///local"}
            }
        }});
        let mut b = Builder::new()
            .manifest("avatar_url_pattern", r#""https://img.example/{page}.png""#)
            .manifest("extensions", &ext.to_string());
        for who in ["amy", "kal", "bad", "unsafe", "other"] {
            b.person(who, None);
        }
        b.finish()
    }
    let net = Arc::new(Net(
        Some(media::base64_decode(PNG_1X1).unwrap()),
        Mutex::new(0),
    ));
    let r = rig_over(images(1), net.clone(), "");
    let e = &r.engine;
    let card = "https://cdn.example/card.png";
    let file = e.avatar(id("amy")).await.unwrap().unwrap();
    let key = media::CacheKey::avatar_square(card, [0, 0, 1]);
    assert_eq!(e.media.get(&key), Some(file.path.clone().into()));
    assert_eq!(e.cached_person_avatar("amy"), e.media.get(&key));
    assert_eq!(e.avatar(id("amy")).await.unwrap(), Some(file));
    assert_eq!(*net.1.lock().unwrap(), 1);
    assert!(e.media.get(&media::CacheKey::avatar(card)).is_none());
    assert_ne!(key, media::CacheKey::avatar_square(card, [1, 0, 1]));
    let url = |engine: &Engine, who: &str| {
        let c = engine.corpus().unwrap();
        c.portrait(c.person(who).unwrap()).unwrap().url
    };
    assert_eq!(url(e, "kal"), "https://cdn.example/kal.png");
    for who in ["bad", "unsafe", "other"] {
        assert_eq!(url(e, who), format!("https://img.example/{who}.png"));
    }
    let newer = rig_over(images(2), net, "");
    assert_eq!(url(&newer.engine, "amy"), "https://img.example/amy.png");
}

#[tokio::test]
async fn a_truncated_host_avatar_is_retried_before_the_first_cache_hit() {
    struct RetryNet(Mutex<u32>);

    #[async_trait]
    impl NetPort for RetryNet {
        async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
            let mut calls = self.0.lock().unwrap();
            *calls += 1;
            Ok(Some(if *calls == 1 {
                b"\x89PNG".to_vec()
            } else {
                media::base64_decode(PNG_1X1).unwrap()
            }))
        }
        async fn reachable(&self, _: &str) -> bool {
            true
        }
    }

    let net = Arc::new(RetryNet(Mutex::new(0)));
    let r = rig_with(net.clone());
    let e = &r.engine;
    assert_eq!(e.host_avatar().await.unwrap(), None);
    assert_eq!(e.cached_host_avatar(), None);
    assert_eq!(e.media.usage(media::CacheGroup::Avatars), (0, 0));
    assert_eq!(*net.0.lock().unwrap(), 1);

    let file = e.host_avatar().await.unwrap().unwrap();
    assert_eq!(
        std::fs::read(&file.path).unwrap(),
        media::base64_decode(PNG_1X1).unwrap()
    );
    assert_eq!(e.host_avatar().await.unwrap(), Some(file));
    assert_eq!(*net.0.lock().unwrap(), 2);
}

#[tokio::test]
async fn changing_folio_urls_invalidates_each_cached_avatar() {
    let net = Arc::new(Net(
        Some(media::base64_decode(PNG_1X1).unwrap()),
        Mutex::new(0),
    ));
    let first = rig_with(net.clone());
    let old = &first.engine;
    let person = old.avatar(id("amy")).await.unwrap().unwrap();
    let host = old.host_avatar().await.unwrap().unwrap();
    let player = old.user_avatar().await.unwrap().unwrap();

    let mut second = rig_over(fixture_with_images("other.example"), net.clone(), "");
    second.engine.media = old.media.clone();
    let e = &second.engine;
    let group = e
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    assert_eq!(e.cached_person_avatar("amy"), None);
    assert_eq!(e.cached_host_avatar(), None);
    assert_eq!(e.group_faces(&group).unwrap().user, None);
    assert_ne!(e.avatar(id("amy")).await.unwrap().unwrap(), person);
    assert_ne!(e.host_avatar().await.unwrap().unwrap(), host);
    let current = e.user_avatar().await.unwrap().unwrap();
    assert_ne!(current, player);
    assert_eq!(
        e.group_faces(&group).unwrap().user,
        Some(Face::File(current.path.into()))
    );
    assert_eq!(*net.1.lock().unwrap(), 6);
}

#[tokio::test]
async fn the_cached_avatar_lookup_never_fetches() {
    let png = media::base64_decode(PNG_1X1).unwrap();
    let net = Arc::new(Net(Some(png), Mutex::new(0)));
    let r = rig_with(net.clone());
    assert_eq!(r.engine.cached_person_avatar("amy"), None);
    assert_eq!(r.engine.cached_host_avatar(), None);
    assert_eq!(*net.1.lock().unwrap(), 0, "a lookup is not a fetch");

    let a = r.engine.avatar(id("amy")).await.unwrap().unwrap();
    let h = r.engine.host_avatar().await.unwrap().unwrap();
    assert_eq!(
        r.engine
            .cached_person_avatar("amy")
            .unwrap()
            .to_string_lossy(),
        a.path
    );
    assert_eq!(
        r.engine.cached_host_avatar().unwrap().to_string_lossy(),
        h.path
    );
    assert_eq!(r.engine.cached_person_avatar("nobody"), None);
}

#[tokio::test]
async fn a_group_offers_its_cached_faces_and_nothing_else_does() {
    let png = media::base64_decode(PNG_1X1).unwrap();
    let r = rig_with(Arc::new(Net(Some(png.clone()), Mutex::new(0))));
    let e = &r.engine;
    let group = e
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    // Nothing cached: members are known but have no picture, so no face to draw.
    let faces = e.group_faces(&group).unwrap();
    assert_eq!(faces.custom, None);
    assert_eq!(faces.user, None);
    assert_eq!(faces.members, vec![None, None]);

    // One member's picture is cached; the order is the group's.
    let a = e.avatar(id("amy")).await.unwrap().unwrap();
    let faces = e.group_faces(&group).unwrap();
    assert_eq!(
        faces.members,
        vec![Some(std::path::PathBuf::from(&a.path)), None]
    );

    // A picture the user set for the group is the group's.
    let set = e
        .set_channel_avatar(
            group.clone(),
            Some(ImagePart {
                mime: "image/png".into(),
                data_base64: media::base64_encode(&png),
            }),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        e.group_faces(&group).unwrap().custom,
        Some(std::path::PathBuf::from(set.path))
    );

    // Direct chats and the host's channel are not groups.
    assert_eq!(
        e.group_faces(&e.open_direct(id("amy")).await.unwrap()),
        None
    );
    assert_eq!(e.group_faces(&e.host_channel().await.unwrap()), None);

    // A composed picture is stored once under its name.
    let key = media::stem(&["notice", "group"]);
    assert_eq!(e.cached_notice_image(&key), None);
    let p = e.store_notice_image(&key, &png).unwrap();
    assert_eq!(e.cached_notice_image(&key), Some(p));
    assert!(e.store_notice_image("../other", &png).is_none());
}

#[tokio::test]
async fn search_in_library_form_filters_by_person() {
    let r = rig();
    let e = &r.engine;
    let all = e.search_corpus("the".into(), vec![], vec![]).await.unwrap();
    assert!(all.hits.len() >= 2);
    let kal = e
        .search_corpus("the".into(), vec![id("kal")], vec![])
        .await
        .unwrap();
    assert!(
        kal.hits
            .iter()
            .all(|h| h.persons.iter().any(|p| p.id.0 == "kal"))
    );
    let empty = e.search_corpus("  ".into(), vec![], vec![]).await.unwrap();
    assert!(empty.hits.is_empty());
}

#[tokio::test]
async fn library_search_filters_by_template_and_units_read_with_neighbours() {
    let r = rig();
    let e = &r.engine;
    assert_eq!(e.corpus_templates().await.unwrap(), ["card", "talk"]);
    let cards = e
        .search_corpus("the".into(), vec![], vec!["card".into()])
        .await
        .unwrap();
    assert!(!cards.hits.is_empty());
    assert!(cards.hits.iter().all(|h| h.template == "card"));

    let read = e.read_unit("u-amy-talk".into(), 1).await.unwrap();
    assert_eq!(read.unit.citation.chunk_id, "u-amy-talk");
    assert!(read.before.is_empty());
    assert_eq!(read.after.len(), 1);
    assert_eq!(read.after[0].text, "Evening fell over camp");
    // Corpus text reads with the user's name in it, here and everywhere else.
    assert!(read.unit.text.contains("Doc"));
    assert_eq!(e.read_unit("nope".into(), 1).await, Err(ApiError::NotFound));
    let back = e.read_unit("u-story1-next".into(), 1).await.unwrap();
    assert_eq!(back.before.len(), 1);
    assert!(back.after.is_empty());
}

#[tokio::test]
async fn saves_switch_keep_their_own_worlds_and_guard_the_open_one() {
    let r = rig();
    let e = &r.engine;
    // The first start has one save, the default, and it is open.
    let all = e.saves().await.unwrap();
    assert_eq!(
        (all.len(), all[0].name.as_str(), all[0].current),
        (1, "default", true)
    );

    name_user(e, "Ada").await;
    e.new_save("second".into()).await.unwrap();
    assert_eq!(e.new_save("Second".into()).await, Err(ApiError::Exists));

    // A reply in flight: nothing that closes the world.
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.switch_save("second".into()).await, Err(ApiError::Busy));
    assert_eq!(
        e.rename_save("default".into(), "main".into()).await,
        Err(ApiError::Busy)
    );
    r.spy.busy.store(false, Ordering::Relaxed);

    e.switch_save("second".into()).await.unwrap();
    assert_eq!(e.home.current_save().as_deref(), Some("second"));
    assert_eq!(
        e.settings().await.unwrap().user_name,
        None,
        "an empty world"
    );
    assert_eq!(r.spy.calls.lock().unwrap().last().unwrap(), "world second");
    assert!(
        e.saves()
            .await
            .unwrap()
            .iter()
            .any(|s| s.name == "second" && s.current)
    );

    e.switch_save("default".into()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );

    // The open save cannot be deleted; another can.
    assert!(matches!(
        e.delete_save("default".into()).await,
        Err(ApiError::Invalid { .. })
    ));
    e.delete_save("second".into()).await.unwrap();
    assert_eq!(
        e.switch_save("second".into()).await,
        Err(ApiError::NotFound)
    );

    // Renaming the open save moves its files and the world with them.
    e.rename_save("default".into(), "main".into())
        .await
        .unwrap();
    assert_eq!(e.home.current_save().as_deref(), Some("main"));
    assert_eq!(r.spy.calls.lock().unwrap().last().unwrap(), "world main");
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
    name_user(e, "Bea").await;

    // Export is a consistent copy; importing it gives a save with the same world.
    let out = e.home.root().join("backup.sqlite");
    e.export_save("main".into(), out.display().to_string())
        .await
        .unwrap();
    let name = e
        .import_save(out.display().to_string(), None, None)
        .await
        .unwrap();
    assert_eq!(name, "backup");
    e.copy_save("main".into(), "twin".into()).await.unwrap();
    e.switch_save("backup".into()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Bea")
    );
    e.switch_save("twin".into()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Bea")
    );
}

#[tokio::test]
async fn a_suggested_group_is_made_once_and_the_line_remembers_it() {
    let r = rig();
    let e = &r.engine;
    let direct = e.open_direct(id("amy")).await.unwrap();
    let person = |p: &str| PersonRef {
        id: id(p),
        name: p.into(),
        pronoun: None,
    };
    let offer = ToolAction::CreateGroup {
        members: vec![person("amy"), person("kal")],
        channel: None,
        purpose: Some("plan a party".into()),
    };
    let (mid, other) = {
        let w = e.w();
        let ch = convert::world_channel(&direct).unwrap();
        let mut calls =
            serde_json::json!([ToolAction::Wrapup, {"tool":"future","value":17}, offer]);
        calls[2]["future"] = true.into();
        let m = world::message::append(
            &w,
            ch,
            &world::Actor::Person(world::PersonId("amy".into())),
            "let us talk",
            Some(&calls),
            None,
            e.now().ms,
        )
        .unwrap();
        (convert::message_id(m), m)
    };
    let invalid = Err(ApiError::Invalid {
        field: "action".into(),
    });
    assert_eq!(e.open_offer(mid.clone(), 0).await, invalid);
    assert_eq!(e.open_offer(mid.clone(), 7).await, invalid);
    let first = e.open_offer(mid.clone(), 1).await.unwrap();
    assert_eq!(e.open_offer(mid.clone(), 1).await.unwrap(), first);
    let groups = |e: &Engine| {
        let w = e.w();
        world::channel::list(&w)
            .unwrap()
            .into_iter()
            .filter(|c| c.kind == world::ChannelKind::Group)
            .count()
    };
    assert_eq!(groups(e), 1);
    // The purpose is the group's topic, and the group's first line is asked for once,
    // naming the person who suggested it.
    let made = world::channel::get(&e.w(), convert::world_channel(&first).unwrap()).unwrap();
    assert_eq!(made.topic.as_deref(), Some("plan a party"));
    // And its name too, so the title stays what the group was made for.
    assert_eq!(made.name.as_deref(), Some("plan a party"));
    assert_eq!(
        r.spy.calls.lock().unwrap().as_slice(),
        [format!("group {} amy plan a party", first.0)]
    );
    // The stored line now names the group, so every front end shows it as opened.
    let stored = world::message::get(&e.w(), other).unwrap();
    let raw = stored.tool_calls.as_ref().unwrap();
    assert_eq!(raw[1], serde_json::json!({"tool":"future","value":17}));
    assert_eq!(raw[2]["future"], true);
    let lines = convert::message(&e.w(), &stored, 0).actions;
    assert_eq!(lines.len(), 2);
    assert!(matches!(&lines[1], ToolAction::CreateGroup { channel: Some(c), .. } if *c == first));
    // A group deleted since is made again, not returned dead.
    e.delete_group(first.clone()).await.unwrap();
    let again = e.open_offer(mid.clone(), 1).await.unwrap();
    assert_ne!(again, first);
    assert_eq!(groups(e), 1);
}

/// A person's message with `lines` under it, in `ch`.
fn offer_message(e: &Engine, ch: &ChannelId, lines: &[ToolAction]) -> MessageId {
    let w = e.w();
    let calls = serde_json::to_value(lines).unwrap();
    let m = world::message::append(
        &w,
        convert::world_channel(ch).unwrap(),
        &world::Actor::Person(world::PersonId("amy".into())),
        "a thought",
        Some(&calls),
        None,
        e.now().ms,
    )
    .unwrap();
    convert::message_id(m)
}

fn person_ref(p: &str) -> PersonRef {
    PersonRef {
        id: id(p),
        name: p.into(),
        pronoun: None,
    }
}

#[tokio::test]
async fn a_reply_must_quote_a_message_of_its_own_channel_and_reaches_the_agent() {
    let r = rig();
    let e = &r.engine;
    e.add_profile(profile("p")).await.unwrap();
    e.set_role(RoleKind::Chat, Some(chat_role("p")))
        .await
        .unwrap();
    let amy = e.open_direct(id("amy")).await.unwrap();
    let kal = e.open_direct(id("kal")).await.unwrap();
    let (a, k) = {
        let w = e.w();
        let user = world::Actor::User;
        let a = world::message::append(
            &w,
            convert::world_channel(&amy).unwrap(),
            &user,
            "one",
            None,
            None,
            1,
        )
        .unwrap();
        let k = world::message::append(
            &w,
            convert::world_channel(&kal).unwrap(),
            &user,
            "two",
            None,
            None,
            2,
        )
        .unwrap();
        (convert::message_id(a), convert::message_id(k))
    };
    assert_eq!(
        e.send_message(amy.clone(), "x".into(), None, Some(k)).await,
        Err(ApiError::Invalid {
            field: "reply_to".into()
        })
    );
    assert_eq!(
        e.send_message(amy.clone(), "x".into(), None, Some(MessageId("99".into())))
            .await,
        Err(ApiError::NotFound)
    );
    e.send_message(amy.clone(), "x".into(), None, Some(a.clone()))
        .await
        .unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("send {} x reply {}", amy.0, a.0)
    );
}

#[tokio::test]
async fn the_favorites_are_pinned_need_no_model_and_only_they_lose_messages() {
    let r = rig();
    let e = &r.engine;
    // No chat endpoint: a note in the favorites still goes through, a chat does not.
    let fav = e.favorites_channel().await.unwrap();
    assert_eq!(e.favorites_channel().await.unwrap(), fav);
    let listed = e.channels().await.unwrap();
    let row = listed.iter().find(|c| c.id == fav).unwrap();
    assert_eq!((row.kind, row.unread), (ChannelKind::Favorites, 0));
    e.send_message(fav.clone(), "note".into(), None, None)
        .await
        .unwrap();
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        &format!("send {} note", fav.0)
    );
    let amy = e.open_direct(id("amy")).await.unwrap();
    assert_eq!(
        e.send_message(amy.clone(), "hi".into(), None, None).await,
        Err(ApiError::NoEndpoint)
    );

    // A message anywhere else cannot be removed; a saved one can.
    let (kept, elsewhere) = {
        let w = e.w();
        let fav_id = convert::world_channel(&fav).unwrap();
        let author = world::Actor::Person(world::PersonId("amy".into()));
        let kept = world::message::append_saved(&w, fav_id, &author, "saved", None, 5).unwrap();
        let other = world::message::append(
            &w,
            convert::world_channel(&amy).unwrap(),
            &world::Actor::User,
            "plain",
            None,
            None,
            6,
        )
        .unwrap();
        (convert::message_id(kept), convert::message_id(other))
    };
    assert_eq!(
        e.delete_saved(elsewhere).await,
        Err(ApiError::Invalid {
            field: "request".into()
        })
    );
    e.delete_saved(kept).await.unwrap();
    let texts: Vec<String> = e
        .history(fav, None, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    // Only the note was not stored here (the spy keeps no messages); the saved one is gone.
    assert!(texts.is_empty(), "{texts:?}");
}

#[tokio::test]
async fn a_description_is_saved_once_and_the_group_change_hook_hears_of_it() {
    let r = rig();
    let e = &r.engine;
    let calls = || r.spy.calls.lock().unwrap().clone();
    let group = e.create_group(vec![id("amy")], None).await.unwrap();
    e.set_topic(group.clone(), Some("  night shift  ".into()))
        .await
        .unwrap();
    let topic = |e: &Engine| {
        world::channel::get(&e.w(), convert::world_channel(&group).unwrap())
            .unwrap()
            .topic
    };
    assert_eq!(topic(e).as_deref(), Some("night shift"));
    assert_eq!(
        calls(),
        [format!(
            "changed {} Described(Some(\"night shift\"))",
            group.0
        )]
    );
    // The same text again changes nothing and says nothing.
    e.set_topic(group.clone(), Some("night shift".into()))
        .await
        .unwrap();
    assert_eq!(calls().len(), 1);
    e.set_topic(group.clone(), Some("   ".into()))
        .await
        .unwrap();
    assert_eq!(topic(e), None);
    assert_eq!(calls().len(), 2);
    // A direct chat has no description.
    let direct = e.open_direct(id("amy")).await.unwrap();
    assert!(e.set_topic(direct, Some("x".into())).await.is_err());
}

#[tokio::test]
async fn members_join_and_leave_a_group_and_the_group_says_so() {
    let r = rig();
    let e = &r.engine;
    let calls = || r.spy.calls.lock().unwrap().clone();
    let group = e.create_group(vec![id("amy")], None).await.unwrap();
    let members = |e: &Engine| {
        world::channel::get(&e.w(), convert::world_channel(&group).unwrap())
            .unwrap()
            .persons()
    };
    // Only people who can answer; nothing changes on a refusal.
    assert_eq!(
        e.add_members(group.clone(), vec![id("kal"), id("zed")])
            .await,
        Err(ApiError::NoPersona { person: id("zed") })
    );
    assert_eq!(members(e).len(), 1);
    assert!(calls().is_empty());

    e.add_members(group.clone(), vec![id("kal"), id("amy")])
        .await
        .unwrap();
    assert_eq!(members(e).len(), 2);
    assert_eq!(calls(), [format!("members {} +kal -", group.0)]);
    // Again: nobody new, nothing said.
    e.add_members(group.clone(), vec![id("kal")]).await.unwrap();
    assert_eq!(calls().len(), 1);

    e.remove_member(group.clone(), id("kal")).await.unwrap();
    assert_eq!(members(e).len(), 1);
    assert_eq!(calls()[1], format!("members {} + -kal", group.0));
    // Not in it: nothing happens. The last person stays.
    e.remove_member(group.clone(), id("kal")).await.unwrap();
    assert_eq!(calls().len(), 2);
    assert_eq!(
        e.remove_member(group.clone(), id("amy")).await,
        Err(ApiError::Invalid {
            field: "request".into()
        })
    );
    assert_eq!(members(e).len(), 1);

    // A direct chat has no roster to edit, and a disabled person cannot be added.
    let direct = e.open_direct(id("amy")).await.unwrap();
    assert!(e.add_members(direct, vec![id("kal")]).await.is_err());
    e.set_mode(Target::Person { id: id("kal") }, Mode::Disabled)
        .await
        .unwrap();
    assert!(e.add_members(group, vec![id("kal")]).await.is_err());
}

#[tokio::test]
async fn the_host_joins_and_leaves_a_group_by_its_own_id_and_is_listed_there() {
    let r = rig();
    let e = &r.engine;
    let calls = || r.spy.calls.lock().unwrap().clone();
    let group = e.create_group(vec![id("amy")], None).await.unwrap();
    let listed = |e: &Engine| -> Vec<String> {
        let channels = e.channels_impl().unwrap();
        channels
            .iter()
            .find(|c| c.id == group)
            .map(|c| c.participants.iter().map(|p| p.id.0.clone()).collect())
            .unwrap_or_default()
    };
    // Written to nothing yet, a group is not listed; give it a line.
    world::message::append(
        &e.w(),
        convert::world_channel(&group).unwrap(),
        &world::Actor::User,
        "hi",
        None,
        None,
        1,
    )
    .unwrap();
    assert_eq!(listed(e), ["amy"]);
    e.add_members(group.clone(), vec![id(HOST_MEMBER)])
        .await
        .unwrap();
    assert_eq!(listed(e), ["amy", HOST_MEMBER]);
    assert_eq!(calls(), [format!("members {} +{HOST_MEMBER} -", group.0)]);
    // Again: nothing new. An invitation of the host works like one of a person.
    e.add_members(group.clone(), vec![id(HOST_MEMBER)])
        .await
        .unwrap();
    assert_eq!(calls().len(), 1);
    e.remove_member(group.clone(), id(HOST_MEMBER))
        .await
        .unwrap();
    assert_eq!(listed(e), ["amy"]);
    assert_eq!(calls()[1], format!("members {} + -{HOST_MEMBER}", group.0));
    let mid = offer_message(
        e,
        &group,
        &[ToolAction::InviteToGroup {
            channel: group.clone(),
            persons: vec![person_ref(HOST_MEMBER)],
        }],
    );
    assert_eq!(
        e.open_invite(mid, 0, id(HOST_MEMBER)).await,
        Ok(group.clone())
    );
    assert_eq!(listed(e), ["amy", HOST_MEMBER]);
    // Never into a direct chat.
    let direct = e.open_direct(id("amy")).await.unwrap();
    assert!(e.add_members(direct, vec![id(HOST_MEMBER)]).await.is_err());
}

#[tokio::test]
async fn an_invitation_adds_the_person_it_names_and_only_them() {
    let r = rig();
    let e = &r.engine;
    let group = e.create_group(vec![id("amy")], None).await.unwrap();
    let mid = offer_message(
        e,
        &group,
        &[ToolAction::InviteToGroup {
            channel: group.clone(),
            persons: vec![person_ref("kal")],
        }],
    );
    let invalid = Err(ApiError::Invalid {
        field: "action".into(),
    });
    assert_eq!(e.open_invite(mid.clone(), 1, id("kal")).await, invalid);
    assert_eq!(e.open_invite(mid.clone(), 0, id("amy")).await, invalid);
    assert_eq!(
        e.open_invite(mid.clone(), 0, id("kal")).await,
        Ok(group.clone())
    );
    // Taking it again changes nothing.
    assert_eq!(e.open_invite(mid, 0, id("kal")).await, Ok(group.clone()));
    let now = world::channel::get(&e.w(), convert::world_channel(&group).unwrap()).unwrap();
    assert_eq!(now.persons().len(), 2);
    assert_eq!(
        r.spy.calls.lock().unwrap().as_slice(),
        [format!("members {} +kal -", group.0)]
    );
}

#[tokio::test]
async fn a_suggested_group_reuses_a_live_one_with_the_same_people_and_purpose() {
    let r = rig();
    let e = &r.engine;
    let existing = e
        .create_group(vec![id("kal"), id("amy")], Some("plan a party".into()))
        .await
        .unwrap();
    let direct = e.open_direct(id("amy")).await.unwrap();
    let offer = |purpose: Option<&str>| ToolAction::CreateGroup {
        members: vec![person_ref("amy"), person_ref("kal")],
        channel: None,
        purpose: purpose.map(str::to_owned),
    };
    let groups = |e: &Engine| {
        world::channel::list(&e.w())
            .unwrap()
            .into_iter()
            .filter(|c| c.kind == world::ChannelKind::Group)
            .count()
    };
    let name_of = |e: &Engine, c: &ChannelId| {
        world::channel::get(&e.w(), convert::world_channel(c).unwrap())
            .unwrap()
            .name
    };
    // The same purpose, in other case and punctuation: the same group, left as it was.
    let mid = offer_message(e, &direct, &[offer(Some("Plan a Party!"))]);
    assert_eq!(e.open_offer(mid, 0).await.unwrap(), existing);
    assert_eq!(groups(e), 1);
    assert_eq!(name_of(e, &existing), None);
    // The group already exists, so it gets no opening line.
    assert!(r.spy.calls.lock().unwrap().is_empty());

    // The same people for another purpose are another group, named by it.
    let mid = offer_message(e, &direct, &[offer(Some("plan a trip"))]);
    let trip = e.open_offer(mid, 0).await.unwrap();
    assert_ne!(trip, existing);
    assert_eq!(groups(e), 2);
    assert_eq!(name_of(e, &trip).as_deref(), Some("plan a trip"));

    // An archived group is not reused: the offer makes a new one.
    e.archive_channel(existing.clone(), true).await.unwrap();
    let mid = offer_message(e, &direct, &[offer(Some("plan a party"))]);
    let fresh = e.open_offer(mid, 0).await.unwrap();
    assert_ne!(fresh, existing);
    assert_eq!(groups(e), 3);
    assert!(
        world::channel::get(&e.w(), convert::world_channel(&existing).unwrap())
            .unwrap()
            .archived
    );
}

#[tokio::test]
async fn a_suggested_group_without_a_purpose_stays_unnamed() {
    let r = rig();
    let e = &r.engine;
    let direct = e.open_direct(id("amy")).await.unwrap();
    let mid = offer_message(
        e,
        &direct,
        &[ToolAction::CreateGroup {
            members: vec![person_ref("amy"), person_ref("kal")],
            channel: None,
            purpose: None,
        }],
    );
    let made = e.open_offer(mid.clone(), 0).await.unwrap();
    let ch = world::channel::get(&e.w(), convert::world_channel(&made).unwrap()).unwrap();
    assert_eq!((ch.name, ch.topic), (None, None));
    // The same people with no purpose are that group.
    let again = offer_message(
        e,
        &direct,
        &[ToolAction::CreateGroup {
            members: vec![person_ref("kal"), person_ref("amy")],
            channel: None,
            purpose: None,
        }],
    );
    assert_eq!(e.open_offer(again, 0).await.unwrap(), made);
}

#[tokio::test]
async fn a_found_person_is_opened_with_the_reason_they_were_found() {
    let r = rig();
    let e = &r.engine;
    let host = e.host_channel().await.unwrap();
    let person = |p: &str| PersonRef {
        id: id(p),
        name: p.into(),
        pronoun: None,
    };
    let calls = serde_json::to_value([ToolAction::FindPeople {
        topic: "forging".into(),
        persons: vec![person("amy")],
    }])
    .unwrap();
    let mid = {
        let w = e.w();
        let ch = convert::world_channel(&host).unwrap();
        let m = world::message::append(
            &w,
            ch,
            &world::Actor::Host,
            "Here is someone.",
            Some(&calls),
            None,
            e.now().ms,
        )
        .unwrap();
        convert::message_id(m)
    };
    let invalid = Err(ApiError::Invalid {
        field: "action".into(),
    });
    assert_eq!(e.open_found(mid.clone(), 3, id("amy")).await, invalid);
    // Only people the line offered.
    assert_eq!(e.open_found(mid.clone(), 0, id("kal")).await, invalid);
    let ch = e.open_found(mid, 0, id("amy")).await.unwrap();
    assert_eq!(ch, e.open_direct(id("amy")).await.unwrap());
    assert_eq!(
        r.spy.calls.lock().unwrap().as_slice(),
        [format!("found {} host forging", ch.0)]
    );
}

/// A complete 1×1 PNG for avatar uploads and the mock image server.
const PNG_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn png_part() -> ImagePart {
    ImagePart {
        mime: "image/png".into(),
        data_base64: PNG_1X1.into(),
    }
}

#[tokio::test]
async fn the_user_avatar_defaults_to_the_player_portrait_and_can_be_replaced() {
    let png = media::base64_decode(PNG_1X1).unwrap();
    let net = Arc::new(Net(Some(png.clone()), Mutex::new(0)));
    let r = rig_with(net.clone());
    let e = &r.engine;

    let default = e.user_avatar().await.unwrap().unwrap();
    assert_eq!(std::fs::read(&default.path).unwrap(), png);
    assert!(default.path.contains("media"));
    e.user_avatar().await.unwrap();
    assert_eq!(*net.1.lock().unwrap(), 1, "cached like a person's avatar");

    let own = e.set_user_avatar(Some(png_part())).await.unwrap().unwrap();
    // Their own lives in the save, not in a file beside it.
    assert!(own.path.starts_with("data:image/png;base64,"));
    assert_eq!(std::fs::read_dir(e.home.uploads()).unwrap().count(), 0);
    assert_eq!(e.user_avatar().await.unwrap().unwrap(), own);
    // The same picture again reads back the same.
    assert_eq!(
        e.set_user_avatar(Some(png_part())).await.unwrap().unwrap(),
        own
    );

    for bytes in [b"<html>".as_slice(), b"\x89PNG"] {
        assert_eq!(
            e.set_user_avatar(Some(ImagePart {
                mime: "image/png".into(),
                data_base64: media::base64_encode(bytes),
            }))
            .await,
            Err(ApiError::Invalid {
                field: "image".into()
            })
        );
        assert_eq!(
            e.user_avatar().await.unwrap().unwrap(),
            own,
            "refusal changes nothing"
        );
    }

    assert_eq!(e.set_user_avatar(None).await.unwrap().unwrap(), default);
    // No portrait configured and none set: nothing.
    assert_eq!(rig().engine.user_avatar().await.unwrap().map(|_| ()), None);
}

#[tokio::test]
async fn the_host_avatar_is_fetched_once_and_absent_without_a_url() {
    let png = media::base64_decode(PNG_1X1).unwrap();
    let net = Arc::new(Net(Some(png.clone()), Mutex::new(0)));
    let r = rig_with(net.clone());
    let file = r.engine.host_avatar().await.unwrap().unwrap();
    assert_eq!(std::fs::read(&file.path).unwrap(), png);
    r.engine.host_avatar().await.unwrap();
    assert_eq!(*net.1.lock().unwrap(), 1, "cached like a person's avatar");
    // Offline: no picture, no error.
    let offline = rig_with(Arc::new(Net(None, Mutex::new(0))));
    assert_eq!(offline.engine.host_avatar().await.unwrap(), None);
}

#[tokio::test]
async fn a_group_rename_cannot_send_its_service_line_to_another_save() {
    struct Switching(std::sync::Weak<Engine>);
    impl Sink for Switching {
        fn emit(&self, event: Event) {
            if matches!(event, Event::WorldChanged(_)) {
                let engine = self.0.upgrade().unwrap();
                // The callback may re-enter the engine. No blocking lock is held.
                assert!(engine.save.try_lock().is_ok());
                assert!(engine.world.try_lock().is_ok());
                assert_eq!(engine.switch_save_impl("second"), Err(ApiError::Busy));
            }
        }
    }
    let mut r = rig();
    let a = r
        .engine
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    r.engine.new_save("second".into()).await.unwrap();
    r.engine.switch_save_impl("second").unwrap();
    let b = r
        .engine
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    assert_eq!(a, b);
    r.engine.switch_save_impl("default").unwrap();
    r.spy.calls.lock().unwrap().clear();
    let e = Arc::new_cyclic(|engine| {
        r.engine.ports.sink = Arc::new(Switching(engine.clone()));
        r.engine
    });
    e.rename_channel(a.clone(), Some("Only in A".into()))
        .await
        .unwrap();
    assert_eq!(e.open_save(), "default");
    assert_eq!(
        *r.spy.calls.lock().unwrap(),
        [format!("changed {} Renamed(Some(\"Only in A\"))", a.0)]
    );
    e.switch_save("second".into()).await.unwrap();
    assert_eq!(
        world::channel::get(&e.w(), convert::world_channel(&b).unwrap())
            .unwrap()
            .name,
        None
    );
}

#[tokio::test]
async fn a_pending_group_hook_pins_only_the_selection_until_cancelled() {
    let r = rig();
    let e = &r.engine;
    let g = e
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    e.new_save("second".into()).await.unwrap();
    let mut rename = e.rename_channel(g, Some("Only in A".into()));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(rename.as_mut().poll(&mut cx).is_pending());
    assert_eq!(e.switch_save("second".into()).await, Err(ApiError::Busy));
    assert_eq!(e.log_out().await, Err(ApiError::Busy));
    assert_eq!(
        e.rename_save("default".into(), "moved".into()).await,
        Err(ApiError::Busy)
    );
    assert_eq!(
        e.set_password(None, Some("pw".into())).await,
        Err(ApiError::Busy)
    );
    // Other foreground work on the same save is still admitted.
    e.set_tier(Tier::Low).await.unwrap();
    drop(rename);
    e.switch_save("second".into()).await.unwrap();
    // A transition also excludes a new command, before it can write or emit.
    let pause = e.pause_save().unwrap();
    assert_eq!(e.set_tier(Tier::High).await, Err(ApiError::Busy));
    drop(pause);
    e.set_tier(Tier::High).await.unwrap();
}

#[tokio::test]
async fn channels_carry_a_name_an_avatar_and_an_archive_flag() {
    let r = rig();
    let e = &r.engine;
    let g = e
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    let wg = convert::world_channel(&g).unwrap();
    {
        let w = e.w();
        world::message::append(&w, wg, &world::Actor::User, "hi", None, None, 1).unwrap();
    }
    let row = |e: &Engine| {
        e.channels_impl()
            .unwrap()
            .into_iter()
            .find(|c| c.id == g)
            .unwrap()
    };
    let fresh = row(e);
    assert_eq!(
        (fresh.name, fresh.avatar, fresh.archived),
        (None, None, false)
    );

    e.rename_channel(g.clone(), Some(" Night shift ".into()))
        .await
        .unwrap();
    // The members are told once per real change, in groups only.
    let told = |r: &Rig| -> Vec<String> {
        r.spy
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("changed"))
            .cloned()
            .collect()
    };
    assert_eq!(
        told(&r),
        [format!("changed {} Renamed(Some(\"Night shift\"))", g.0)]
    );
    e.rename_channel(g.clone(), Some("Night shift".into()))
        .await
        .unwrap();
    assert_eq!(told(&r).len(), 1, "an unchanged name tells nobody");
    let file = e
        .set_channel_avatar(g.clone(), Some(png_part()))
        .await
        .unwrap()
        .unwrap();
    e.archive_channel(g.clone(), true).await.unwrap();
    let c = row(e);
    assert_eq!(c.name.as_deref(), Some("Night shift"));
    assert_eq!(c.avatar, Some(file));
    assert!(c.archived);
    assert!(matches!(
        r.events.take().last(),
        Some(Event::WorldChanged(_))
    ));

    // The user writing does not bring it back; a person does.
    {
        let w = e.w();
        world::message::append(&w, wg, &world::Actor::User, "again", None, None, 2).unwrap();
    }
    assert!(row(e).archived);
    {
        let w = e.w();
        let amy = world::Actor::Person(world::PersonId("amy".into()));
        world::message::append(&w, wg, &amy, "here", None, None, 3).unwrap();
    }
    assert!(!row(e).archived);

    e.rename_channel(g.clone(), None).await.unwrap();
    assert_eq!(
        told(&r).last().map(String::as_str),
        Some(format!("changed {} Renamed(None)", g.0).as_str())
    );
    assert_eq!(e.set_channel_avatar(g.clone(), None).await.unwrap(), None);
    let c = row(e);
    assert!(c.name.is_none() && c.avatar.is_none());

    let host = e.host_channel().await.unwrap();
    assert_eq!(
        e.archive_channel(host, true).await,
        Err(ApiError::Invalid {
            field: "channel".into()
        })
    );
    for data_base64 in ["!!".into(), media::base64_encode(b"\x89PNG")] {
        assert_eq!(
            e.set_channel_avatar(
                g.clone(),
                Some(ImagePart {
                    mime: "image/png".into(),
                    data_base64
                })
            )
            .await,
            Err(ApiError::Invalid {
                field: "image".into()
            })
        );
        assert!(row(e).avatar.is_none());
    }
}

#[tokio::test]
async fn another_process_writing_the_world_is_noticed() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    // The first look only records where things stand.
    assert_eq!(e.poll_external().unwrap(), 0);
    assert_eq!(e.poll_external().unwrap(), 0);
    r.events.take();

    // The terminal: its own connection to the same file.
    let other = world::World::open(e.home.save_path(&e.home.current_save().unwrap())).unwrap();
    let said = world::message::append(
        &other,
        wc,
        &world::Actor::User,
        "from the terminal",
        None,
        None,
        5,
    )
    .unwrap();
    let mine = world::message::append(
        &other,
        wc,
        &world::Actor::User,
        "from my agent",
        None,
        None,
        6,
    )
    .unwrap();
    // The agent's message was announced by this process already.
    let announced = e.history_impl(&ch, None, 10).unwrap();
    let mine_id = announced
        .iter()
        .find(|m| m.text == "from my agent")
        .unwrap()
        .id
        .clone();
    e.ports
        .seen
        .record(&Event::MessageAdded(api::events::MessageAdded {
            message: announced.iter().find(|m| m.id == mine_id).unwrap().clone(),
        }));

    // While a reply is being written nothing is announced.
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
    r.spy.busy.store(false, Ordering::Relaxed);

    assert_eq!(e.poll_external().unwrap(), 1);
    let events = r.events.take();
    let added: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::MessageAdded(m) => Some(m.message.text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(added, ["from the terminal"]);
    assert!(events.iter().any(|ev| matches!(ev,
        Event::WorldChanged(w) if w.changes.contains(&WorldChange::Channel { id: ch.clone() }))));
    let _ = (said, mine);

    // Nothing new, nothing announced.
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
}

/// Appends as the terminal would: a second connection to the open save's file.
fn terminal_says(e: &Engine, ch: &ChannelId, text: &str) {
    let other = world::World::open(e.home.save_path(&e.home.current_save().unwrap())).unwrap();
    let wc = convert::world_channel(ch).unwrap();
    world::message::append(&other, wc, &world::Actor::User, text, None, None, 5).unwrap();
}

fn added(events: Vec<Event>) -> Vec<String> {
    events
        .iter()
        .filter_map(|ev| match ev {
            Event::MessageAdded(m) => Some(m.message.text.clone()),
            _ => None,
        })
        .collect()
}

fn person_says(e: &Engine, ch: &ChannelId, text: &str) -> world::MessageId {
    let other = world::World::open(e.home.world().unwrap()).unwrap();
    let wc = convert::world_channel(ch).unwrap();
    let who = world::Actor::Person("amy".into());
    world::message::append(&other, wc, &who, text, None, None, 7).unwrap()
}

#[tokio::test]
async fn the_badge_is_the_messages_after_the_saved_read_cursor() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let unread = |e: &Engine| {
        e.channels_impl()
            .unwrap()
            .into_iter()
            .find(|c| c.id == ch)
            .map_or(0, |c| c.unread)
    };
    terminal_says(e, &ch, "mine");
    assert_eq!(unread(e), 0, "the user's own words are never unread");
    person_says(e, &ch, "one");
    let last = person_says(e, &ch, "two");
    assert_eq!(unread(e), 2);
    e.mark_read(ch.clone(), convert::message_id(last))
        .await
        .unwrap();
    assert_eq!(unread(e), 0);
    // Written while the app was closed: exactly one.
    person_says(e, &ch, "three");
    assert_eq!(unread(e), 1);
}

#[tokio::test]
async fn messages_written_before_the_first_look_are_not_announced() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    person_says(e, &ch, "while closed");
    r.events.take();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(added(r.events.take()).is_empty());
}

#[tokio::test]
async fn this_processs_own_writes_are_never_announced_by_the_poll() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    // The engine's own connection is the one that polls, so its commits leave
    // `data_version` alone.
    e.rename_channel(ch.clone(), Some("Night".into()))
        .await
        .unwrap();
    r.events.take();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());

    // Another process's message arrives once.
    terminal_says(e, &ch, "theirs");
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["theirs"]);
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
}

#[tokio::test]
async fn the_poll_follows_a_save_switch_to_the_new_file() {
    let r = rig();
    let e = &r.engine;
    let old = e.open_direct(id("amy")).await.unwrap();
    e.poll_external().unwrap();
    e.new_save("second".into()).await.unwrap();
    e.switch_save("second".into()).await.unwrap();
    let ch = e.open_direct(id("amy")).await.unwrap();
    // The first look at a new file only records where it stands.
    assert_eq!(e.poll_external().unwrap(), 0);
    r.events.take();

    terminal_says(e, &ch, "in the new save");
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["in the new save"]);

    // Writes to the save that was left are nobody's business now.
    let left = world::World::open(e.home.save_path("default")).unwrap();
    let wc = convert::world_channel(&old).unwrap();
    world::message::append(&left, wc, &world::Actor::User, "elsewhere", None, None, 9).unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
}

#[tokio::test]
async fn a_save_switch_forgets_both_announced_ids_and_pending_rewinds() {
    let mut r = rig();
    let e = &mut r.engine;
    e.ports.sink = Arc::new(crate::tracking::Tracking {
        inner: r.events.clone(),
        seen: e.ports.seen.clone(),
    });
    let ch = e.open_direct(id("amy")).await.unwrap();
    e.poll_external().unwrap();
    terminal_says(e, &ch, "first save");
    assert_eq!(e.poll_external().unwrap(), 1);
    let first = e.history_impl(&ch, None, 1).unwrap().pop().unwrap();
    assert!(e.ports.seen.has(&first.id.0));
    e.ports.seen.record(&Event::Rewound(api::events::Rewound {
        channel: ch,
        from: MessageId("9".into()),
    }));
    e.new_save("second".into()).await.unwrap();
    e.switch_save("second".into()).await.unwrap();
    assert!(!e.ports.seen.has(&first.id.0));
    assert!(!e.ports.seen.take_rewound());
    let ch = e.open_direct(id("amy")).await.unwrap();
    e.poll_external().unwrap();
    r.events.take();
    terminal_says(e, &ch, "second save");
    assert_eq!(e.history_impl(&ch, None, 1).unwrap()[0].id, first.id);
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["second save"]);
    e.log_out_impl().unwrap();
    assert!(!e.ports.seen.has(&first.id.0));
    assert_eq!(e.poll_external().unwrap(), 0);
}

#[tokio::test]
async fn unlock_does_not_reuse_a_placeholder_cursor_or_replay_old_rows() {
    let r = rig();
    let ch = r.engine.open_direct(id("amy")).await.unwrap();
    terminal_says(&r.engine, &ch, "already there");
    let first = r.engine.history_impl(&ch, None, 1).unwrap().pop().unwrap();
    r.engine
        .set_password(None, Some("pw".into()))
        .await
        .unwrap();
    let other = reopen(&r, None);
    assert_eq!(other.poll_external().unwrap(), 0);
    other
        .ports
        .seen
        .record(&Event::MessageAdded(api::events::MessageAdded {
            message: first.clone(),
        }));
    other.unlock("default".into(), "pw".into()).await.unwrap();
    assert!(!other.ports.seen.has(&first.id.0));
    assert_eq!(other.poll_external().unwrap(), 0);
    let wc = convert::world_channel(&ch).unwrap();
    world::message::append(&r.engine.w(), wc, &world::Actor::User, "new", None, None, 2).unwrap();
    assert_eq!(other.poll_external().unwrap(), 1);
}

#[tokio::test]
async fn unchanged_or_busy_polls_skip_the_tables_and_a_failed_read_is_retried() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    // A local broken view fails any read of the table, but leaves data_version
    // alone and cannot affect the other connection writing to the real table.
    e.w()
        .execute_batch("CREATE TEMP VIEW message AS SELECT id FROM missing_table")
        .unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    terminal_says(e, &ch, "try again");
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.poll_external().unwrap(), 0);
    r.spy.busy.store(false, Ordering::Relaxed);
    assert!(e.poll_external().is_err());
    e.w().execute_batch("DROP VIEW temp.message").unwrap();
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(added(r.events.take()), ["try again"]);
    assert_eq!(e.poll_external().unwrap(), 0);
}

#[tokio::test]
async fn announced_rows_do_not_trigger_legacy_picture_migration() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    e.poll_external().unwrap();
    terminal_says(e, &ch, "already shown");
    let view = e.history_impl(&ch, None, 1).unwrap().pop().unwrap();
    let id = convert::world_message(&view.id).unwrap();
    e.ports
        .seen
        .record(&Event::MessageAdded(api::events::MessageAdded {
            message: view,
        }));
    let legacy = serde_json::json!({"file": "no-longer-present"});
    world::message::set_attachment(&e.w(), id, &legacy).unwrap();
    assert_eq!(e.poll_external().unwrap(), 0);
    assert_eq!(
        world::message::get(&e.w(), id).unwrap().attachment,
        Some(legacy)
    );
}

#[tokio::test]
async fn switching_from_a_sink_stops_the_old_page_without_holding_engine_locks() {
    struct Switching {
        engine: std::sync::Weak<Engine>,
        events: Arc<Recorder>,
    }
    impl Sink for Switching {
        fn emit(&self, event: Event) {
            let e = self.engine.upgrade().unwrap();
            assert!(e.save.try_lock().is_ok());
            assert!(e.world.try_lock().is_ok());
            assert!(e.watch.try_lock().is_ok());
            if matches!(event, Event::MessageAdded(_)) {
                assert_eq!(e.poll_external().unwrap(), 0);
                e.switch_save_impl("second").unwrap();
            }
            self.events.emit(event);
        }
    }
    let mut r = rig();
    let ch = r.engine.open_direct(id("amy")).await.unwrap();
    r.engine.new_save("second".into()).await.unwrap();
    r.engine.poll_external().unwrap();
    terminal_says(&r.engine, &ch, "one");
    terminal_says(&r.engine, &ch, "two");
    r.events.take();
    let e = Arc::new_cyclic(|engine| {
        r.engine.ports.sink = Arc::new(Switching {
            engine: engine.clone(),
            events: r.events.clone(),
        });
        r.engine
    });
    assert_eq!(e.poll_external().unwrap(), 1);
    assert_eq!(e.open_save(), "second");
    let events = r.events.take();
    assert_eq!(events.len(), 1, "no stale digest or second message");
    assert_eq!(added(events), ["one"]);
    assert_eq!(e.poll_external().unwrap(), 0);
}

#[tokio::test]
async fn the_watcher_ends_when_its_engine_is_dropped() {
    let r = rig();
    let engine = Arc::new(r.engine);
    let task = tokio::spawn(Engine::watch_every(
        Arc::downgrade(&engine),
        std::time::Duration::from_millis(10),
    ));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!task.is_finished());
    drop(engine);
    tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .expect("the watcher stops")
        .unwrap();
}

#[tokio::test]
async fn export_while_another_connection_writes_is_a_consistent_copy() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    let path = e.home.save_path(&e.home.current_save().unwrap());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let w = world::World::open(path).unwrap();
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                world::message::append(
                    &w,
                    wc,
                    &world::Actor::User,
                    &format!("m{n}"),
                    None,
                    None,
                    n,
                )
                .unwrap();
            }
            n
        }
    });
    let dir = e.home.root().join("out");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..5 {
        let file = dir.join(format!("copy{i}.sqlite"));
        e.export_save("default".into(), file.display().to_string())
            .await
            .unwrap();
        // Each copy opens, passes the integrity check and holds whole messages only.
        let copy = rusqlite::Connection::open(&file).unwrap();
        let ok: String = copy
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        let (count, max): (i64, i64) = copy
            .query_row(
                "SELECT count(*), coalesce(max(id), 0) FROM message",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, max, "no message missing below the newest");
    }
    stop.store(true, Ordering::Relaxed);
    assert!(writer.join().unwrap() > 0);
}

#[tokio::test]
async fn a_group_picture_is_a_file_and_the_users_own_stays_in_the_save() {
    let r = rig();
    let e = &r.engine;
    let g = e
        .create_group(vec![id("amy"), id("kal")], None)
        .await
        .unwrap();
    let group = e
        .set_channel_avatar(g.clone(), Some(png_part()))
        .await
        .unwrap()
        .unwrap();
    let own = e.set_user_avatar(Some(png_part())).await.unwrap().unwrap();
    assert_ne!(group, own);
    assert_eq!(std::fs::read_dir(e.home.uploads()).unwrap().count(), 1);

    e.set_channel_avatar(g, None).await.unwrap();
    assert_eq!(e.user_avatar().await.unwrap(), Some(own));
}

#[tokio::test]
async fn the_bio_is_trimmed_bounded_and_rolls_the_logs_over_when_it_changes() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    r.spy.calls.lock().unwrap().clear();
    let mut s = e.settings().await.unwrap();
    assert_eq!(s.bio, None);
    s.bio = Some("  Runs the night shift.  ".into());
    Api::update_settings(e, s.clone()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().bio.as_deref(),
        Some("Runs the night shift.")
    );
    assert_eq!(*r.spy.calls.lock().unwrap(), ["rename"]);
    // The same bio again changes nothing and rolls nothing.
    Api::update_settings(e, e.settings().await.unwrap())
        .await
        .unwrap();
    assert_eq!(r.spy.calls.lock().unwrap().len(), 1);

    s.bio = Some("x".repeat(world::settings::BIO_MAX + 1));
    assert_eq!(
        Api::update_settings(e, s.clone()).await,
        Err(ApiError::Invalid {
            field: "bio".into()
        })
    );
    s.bio = Some("   ".into());
    Api::update_settings(e, s).await.unwrap();
    assert_eq!(e.settings().await.unwrap().bio, None);
    assert_eq!(r.spy.calls.lock().unwrap().len(), 2);
}

/// A second engine on the same home, as a restarted process would be.
fn reopen(r: &Rig, password: Option<&str>) -> Engine {
    let password = password.map(|value| {
        let Start::Open(save) = r.engine.home().start_save() else {
            panic!("a password requires a selected save");
        };
        ReopenPassword {
            path: r.engine.home().save_path(&save),
            value: value.to_owned(),
        }
    });
    reload(r, password)
}

fn reload(r: &Rig, password: Option<ReopenPassword>) -> Engine {
    let ports = Ports {
        agent: r.spy.clone(),
        clock: Arc::new(FixedClock(at("2026-03-05T12:00:00+00:00"))),
        ..Ports::default()
    };
    Engine::open_with_password(
        r.engine.home().clone(),
        Some(r._folio.path().to_path_buf()),
        ports,
        password,
    )
    .unwrap()
}

#[tokio::test]
async fn reload_password_belongs_to_one_home_and_save_even_if_the_password_matches() {
    let r = rig();
    let desktop = &r.engine;
    desktop
        .set_password(None, Some("shared".into()))
        .await
        .unwrap();
    let terminal = reload(&r, desktop.open_password());
    assert!(!terminal.app_status().await.unwrap().locked);
    terminal.new_save("other".into()).await.unwrap();
    terminal.switch_save("other".into()).await.unwrap();
    let plain = reload(&r, desktop.open_password());
    assert_eq!(plain.open_save(), "other");
    assert!(plain.open_password().is_none());
    assert!(!plain.app_status().await.unwrap().locked);
    drop(plain);
    terminal
        .set_password(None, Some("shared".into()))
        .await
        .unwrap();
    assert!(
        reload(&r, desktop.open_password())
            .app_status()
            .await
            .unwrap()
            .locked
    );
    assert!(
        !reload(&r, terminal.open_password())
            .app_status()
            .await
            .unwrap()
            .locked
    );
    let other = rig();
    other
        .engine
        .set_password(None, Some("shared".into()))
        .await
        .unwrap();
    assert!(
        reload(&other, desktop.open_password())
            .app_status()
            .await
            .unwrap()
            .locked
    );
    desktop.log_out().await.unwrap();
    assert!(desktop.open_password().is_none());
}

#[tokio::test]
async fn a_locked_save_rejects_writes_and_resumes_only_after_unlock() {
    let r = rig();
    r.engine.set_tier(Tier::Low).await.unwrap();
    r.engine
        .set_password(None, Some("pw".into()))
        .await
        .unwrap();
    let e = reopen(&r, None);
    assert!(e.app_status().await.unwrap().locked);
    let settings = e.settings().await.unwrap();
    assert_eq!(e.set_tier(Tier::High).await, Err(ApiError::Locked));
    assert_eq!(e.update_settings(settings).await, Err(ApiError::Locked));
    assert_eq!(e.set_away(true).await, Err(ApiError::Locked));
    assert_eq!(e.open_direct(id("amy")).await, Err(ApiError::Locked));
    assert_eq!(e.host_channel().await, Err(ApiError::Locked));
    assert!(e.channels().await.unwrap().is_empty());
    e.unlock("default".into(), "pw".into()).await.unwrap();
    assert_eq!(e.quota().await.unwrap().tier, Tier::Low);
    e.set_tier(Tier::High).await.unwrap();
    assert_eq!(e.quota().await.unwrap().tier, Tier::High);
}

#[tokio::test]
async fn encryption_turns_on_changes_and_off_and_a_locked_start_waits_for_the_password() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    e.set_user_avatar(Some(png_part())).await.unwrap();
    let file = e.home.save_path("default");
    assert!(!e.saves().await.unwrap()[0].encrypted);

    // Needs a password that is a password, and one that fits the file's state.
    assert!(matches!(
        e.set_password(None, None).await,
        Err(ApiError::Invalid { .. })
    ));
    assert!(matches!(
        e.set_password(Some("x".into()), Some("y".into())).await,
        Err(ApiError::Invalid { .. })
    ));
    assert!(matches!(
        e.set_password(None, Some(String::new())).await,
        Err(ApiError::Invalid { .. })
    ));
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(
        e.set_password(None, Some("one".into())).await,
        Err(ApiError::Busy)
    );
    r.spy.busy.store(false, Ordering::Relaxed);

    e.set_password(None, Some("one".into())).await.unwrap();
    assert!(e.saves().await.unwrap()[0].encrypted);
    assert_eq!(
        r.spy.calls.lock().unwrap().last().unwrap(),
        "world default locked"
    );
    // The engine goes on over the encrypted file.
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
    // A three-byte name can occur by chance in an encrypted database.
    const MARKER: &str = "Beatrice-sample";
    name_user(e, MARKER).await;

    // Nothing but the one file (and its lock); its words are not readable.
    let names: Vec<_> = std::fs::read_dir(e.home.saves())
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .filter(|n| !n.to_string_lossy().ends_with(".lock"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(
        !std::fs::read(&file)
            .unwrap()
            .windows(MARKER.len())
            .any(|w| w == MARKER.as_bytes())
    );

    // A restart without the password is locked; with a wrong one too; with it, open.
    let locked = reopen(&r, None);
    assert!(locked.app_status().await.unwrap().locked);
    let wrong = reopen(&r, Some("nope"));
    assert!(wrong.app_status().await.unwrap().locked);
    assert_eq!(
        wrong.unlock("default".into(), "nope".into()).await,
        Err(ApiError::WrongPassword)
    );
    assert!(
        wrong.app_status().await.unwrap().locked,
        "a wrong password changes nothing"
    );
    wrong.unlock("default".into(), "one".into()).await.unwrap();
    assert!(!wrong.app_status().await.unwrap().locked);
    assert_eq!(
        wrong.settings().await.unwrap().user_name.as_deref(),
        Some(MARKER)
    );
    assert!(
        wrong
            .user_avatar()
            .await
            .unwrap()
            .unwrap()
            .path
            .starts_with("data:image/png")
    );
    assert!(!reopen(&r, Some("one")).app_status().await.unwrap().locked);

    // A locked engine does not turn encryption on, off or over.
    assert_eq!(
        locked.set_password(Some("one".into()), None).await,
        Err(ApiError::Locked)
    );

    // Change it: the old one stops working, and the old one is asked for. (Another
    // process with the save open would refuse the rewrite, so they leave first.)
    drop((locked, wrong));
    assert_eq!(
        e.set_password(Some("bad".into()), Some("two".into())).await,
        Err(ApiError::WrongPassword)
    );
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some(MARKER)
    );
    e.set_password(Some("one".into()), Some("two".into()))
        .await
        .unwrap();
    assert!(reopen(&r, Some("one")).app_status().await.unwrap().locked);
    assert!(!reopen(&r, Some("two")).app_status().await.unwrap().locked);

    // A missing plugin does not affect portability or the encryption boundary.
    world::plugin_state::replace(
        &e.w(),
        "portable",
        &serde_json::Value::Null,
        7,
        &serde_json::json!({"theme":"blue"}),
    )
    .unwrap();
    // Export stays encrypted under the same password; importing it asks for that.
    let out = e.home.root().join("backup.sqlite");
    e.export_save("default".into(), out.display().to_string())
        .await
        .unwrap();
    assert!(world::cipher::is_encrypted(&out));
    assert_eq!(
        e.import_save(out.display().to_string(), None, None).await,
        Err(ApiError::Locked)
    );
    assert_eq!(
        e.import_save(out.display().to_string(), None, Some("one".into()))
            .await,
        Err(ApiError::WrongPassword)
    );
    assert_eq!(
        e.import_save(out.display().to_string(), None, Some("two".into()))
            .await
            .unwrap(),
        "backup"
    );
    assert!(e.saves().await.unwrap().iter().all(|s| s.encrypted));
    let imported = world::World::open_existing(e.home.save_path("backup"), Some("two")).unwrap();
    assert_eq!(
        world::plugin_state::read(&imported, "portable").unwrap(),
        serde_json::json!({"version":7,"data":{"theme":"blue"}})
    );
    drop(imported);
    // Another save needs its password to be switched to once this process forgets it.
    let again = reopen(&r, Some("two"));
    assert_eq!(
        again.switch_save("backup".into()).await,
        Err(ApiError::Locked)
    );
    again.unlock("backup".into(), "two".into()).await.unwrap();
    again.switch_save("backup".into()).await.unwrap();

    // Off again: plain, one file, the data intact.
    assert_eq!(
        e.set_password(Some("bad".into()), None).await,
        Err(ApiError::WrongPassword)
    );
    e.set_password(Some("two".into()), None).await.unwrap();
    assert!(!world::cipher::is_encrypted(&file));
    // (`again` switched the home's current save to the import.)
    e.home.set_current_save("default").unwrap();
    assert!(!reopen(&r, None).app_status().await.unwrap().locked);
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some(MARKER)
    );
}

#[tokio::test]
async fn a_rename_that_cannot_finish_leaves_the_open_save_open_under_its_old_name() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;

    // The new name cannot be written for the next start.
    let current = e.home.root().join("current_save");
    let _ = std::fs::remove_file(&current);
    std::fs::create_dir(&current).unwrap();
    assert!(
        e.rename_save("default".into(), "main".into())
            .await
            .is_err()
    );
    std::fs::remove_dir(&current).unwrap();
    std::fs::write(&current, "default").unwrap();
    assert!(e.home.save_path("default").exists());
    assert!(!e.home.save_path("main").exists());
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
    // The write above is in the live world, and new writes land in the file.
    name_user(e, "Bea").await;
    let on_disk = world::World::open(e.home.save_path("default")).unwrap();
    assert_eq!(
        world::settings::get::<String>(&on_disk, "user.name")
            .unwrap()
            .as_deref(),
        Some("Bea")
    );
    drop(on_disk);

    // The file will not reopen under the password this process holds: the files go back
    // and the engine says it is locked instead of writing to a blank world.
    e.passwords
        .lock()
        .unwrap()
        .insert("default".into(), "wrong".into());
    assert!(
        e.rename_save("default".into(), "main".into())
            .await
            .is_err()
    );
    assert!(e.home.save_path("default").exists());
    assert!(!e.home.save_path("main").exists());
    assert_eq!(e.home.current_save().as_deref(), Some("default"));
    assert!(e.locked.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_rewind_frees_ids_that_a_terminal_write_then_reuses() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    let sent = {
        let w = e.w();
        world::message::append(&w, wc, &world::Actor::User, "mine", None, None, 4).unwrap()
    };
    let view = e.history_impl(&ch, None, 10).unwrap().pop().unwrap();
    e.ports
        .seen
        .record(&Event::MessageAdded(api::events::MessageAdded {
            message: view.clone(),
        }));
    assert_eq!(e.poll_external().unwrap(), 0);
    r.events.take();

    // The user takes it back (the agent's rewind announces `Rewound` through the sink).
    {
        let w = e.w();
        world::rewind::rewind(&w, wc, sent).unwrap();
    }
    e.ports.seen.record(&Event::Rewound(api::events::Rewound {
        channel: ch.clone(),
        from: view.id.clone(),
    }));
    // The terminal's next message gets the freed id.
    terminal_says(e, &ch, "from the terminal");
    assert_eq!(e.poll_external().unwrap(), 1);
}

#[tokio::test]
async fn a_deleted_newest_message_frees_its_id_for_the_terminal_to_reuse() {
    let r = rig();
    let e = &r.engine;
    let ch = e.open_direct(id("amy")).await.unwrap();
    let wc = convert::world_channel(&ch).unwrap();
    let said = {
        let w = e.w();
        world::message::append(&w, wc, &world::Actor::User, "mine", None, None, 4).unwrap()
    };
    let view = e.history_impl(&ch, None, 10).unwrap().pop().unwrap();
    e.ports
        .seen
        .record(&Event::MessageAdded(api::events::MessageAdded {
            message: view.clone(),
        }));
    assert_eq!(e.poll_external().unwrap(), 0);
    {
        let w = e.w();
        world::message::remove(&w, said).unwrap();
    }
    e.ports
        .seen
        .record(&Event::MessageRemoved(api::events::MessageRemoved {
            channel: ch.clone(),
            message: view.id.clone(),
        }));
    assert!(!e.ports.seen.has(&view.id.0));
    terminal_says(e, &ch, "from the terminal");
    assert_eq!(e.poll_external().unwrap(), 1);
}

// ---- first run: the save picker, log out, the corpus ----

#[tokio::test]
async fn a_home_with_no_save_shows_the_picker_and_a_switch_opens_and_records_one() {
    let home = temp_home();
    let e = Engine::open(home.clone(), None, Ports::default()).unwrap();
    let s = e.app_status().await.unwrap();
    assert_eq!((s.save, s.missing_save), (None, None));
    assert_eq!(s.saves_dir, home.saves().display().to_string());
    assert_eq!(s.home_dir, home.root().display().to_string());
    assert!(home.current_save().is_none());

    e.new_save("first".into()).await.unwrap();
    e.switch_save("first".into()).await.unwrap();
    assert_eq!(e.app_status().await.unwrap().save.as_deref(), Some("first"));
    assert_eq!(home.current_save().as_deref(), Some("first"));
    assert!(e.saves().await.unwrap()[0].current);
}

#[tokio::test]
async fn the_picker_can_read_defaults_but_the_stand_in_is_read_only() {
    let r = rig();
    let e = &r.engine;
    e.log_out().await.unwrap();
    assert_eq!(e.set_tier(Tier::High).await, Err(ApiError::NotFound));
    assert_eq!(e.presence().await, Err(ApiError::NotFound));
    assert!(e.channels().await.unwrap().is_empty());
    assert!(e.settings().await.unwrap().user_name.is_none());
    e.coldstart().await.unwrap();
    e.roster().await.unwrap();
    e.quota().await.unwrap();
    assert!(!e.away().await.unwrap());
    assert!(world::settings::set(&e.w(), world::settings::USER_INTRODUCED, &true).is_err());
    assert!(e.app_status().await.unwrap().needs_setup);
    e.switch_save("default".into()).await.unwrap();
    e.set_tier(Tier::High).await.unwrap();
}

#[tokio::test]
async fn a_recorded_save_that_is_gone_shows_the_picker_and_says_which() {
    let home = temp_home();
    home.create().unwrap();
    home.set_current_save("renamed-elsewhere").unwrap();
    let e = Engine::open(home.clone(), None, Ports::default()).unwrap();
    let s = e.app_status().await.unwrap();
    assert_eq!(s.save, None);
    assert_eq!(s.missing_save.as_deref(), Some("renamed-elsewhere"));
    // Opening another one clears the note.
    e.new_save("b".into()).await.unwrap();
    e.switch_save("b".into()).await.unwrap();
    assert_eq!(e.app_status().await.unwrap().missing_save, None);
}

#[tokio::test]
async fn log_out_closes_the_save_clears_the_record_and_the_next_start_picks() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    e.log_out().await.unwrap();
    assert_eq!(e.app_status().await.unwrap().save, None);
    assert!(e.saves().await.unwrap().iter().all(|s| !s.current));
    assert_eq!(
        e.home.start_save(),
        crate::home::Start::Pick { missing: None }
    );
    // The terminal or a restarted app comes up at the picker too.
    assert_eq!(reopen(&r, None).app_status().await.unwrap().save, None);
    // Logging out twice is harmless; the save is untouched and opens again.
    e.log_out().await.unwrap();
    e.switch_save("default".into()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
    assert_eq!(
        reopen(&r, None).app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
}

#[tokio::test]
async fn saves_are_managed_with_none_open() {
    let r = rig();
    let e = &r.engine;
    e.log_out().await.unwrap();
    e.new_save("a".into()).await.unwrap();
    e.copy_save("a".into(), "b".into()).await.unwrap();
    e.rename_save("b".into(), "c".into()).await.unwrap();
    let out = e.home.root().join("nosave.sqlite");
    e.export_save("a".into(), out.display().to_string())
        .await
        .unwrap();
    let name = e
        .import_save(out.display().to_string(), Some("d".into()), None)
        .await
        .unwrap();
    assert_eq!(name, "d");
    e.delete_save("c".into()).await.unwrap();
    let names: Vec<String> = e
        .saves()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(names.contains(&"a".to_string()) && names.contains(&"d".to_string()));
    assert!(!names.contains(&"b".to_string()) && !names.contains(&"c".to_string()));
    assert_eq!(e.app_status().await.unwrap().save, None);
}

#[tokio::test]
async fn log_out_forgets_the_password_and_waits_for_an_idle_engine() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    e.set_password(None, Some("pw".into())).await.unwrap();
    e.log_out().await.unwrap();
    assert_eq!(e.switch_save("default".into()).await, Err(ApiError::Locked));
    e.unlock("default".into(), "pw".into()).await.unwrap();
    e.switch_save("default".into()).await.unwrap();

    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.log_out().await, Err(ApiError::Busy));
    assert_eq!(
        e.app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
}

#[tokio::test]
async fn two_clients_on_one_home_start_on_the_same_last_save() {
    let r = rig();
    let e = &r.engine;
    e.new_save("second".into()).await.unwrap();
    e.switch_save("second".into()).await.unwrap();
    // The other client keeps what it had open until it restarts (it was on `default`).
    let started_before = e.app_status().await.unwrap().save;
    assert_eq!(started_before.as_deref(), Some("second"));
    let terminal = reopen(&r, None);
    assert_eq!(
        terminal.app_status().await.unwrap().save.as_deref(),
        Some("second")
    );
    // And it writes the record on its own switch, which the app reads at its next start.
    terminal.switch_save("default".into()).await.unwrap();
    assert_eq!(
        reopen(&r, None).app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
}

#[tokio::test]
async fn choosing_a_corpus_checks_it_remembers_it_and_asks_for_a_reopen() {
    let reopened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reopened.clone();
    let home = temp_home();
    let ports = Ports {
        restart: Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }),
        ..Ports::default()
    };
    let e = Engine::open(home.clone(), None, ports).unwrap();
    assert_eq!(e.app_status().await.unwrap().corpus, CorpusState::Missing);

    assert_eq!(
        e.set_corpus("/no/such/file.folio".into()).await,
        Err(ApiError::NotFound)
    );
    let junk = home.root().join("junk.folio");
    std::fs::write(&junk, b"not a database").unwrap();
    assert_eq!(
        e.set_corpus(junk.display().to_string()).await,
        Err(ApiError::Invalid {
            field: "corpus".into()
        })
    );
    let bad = Builder::new().manifest("format_version", "99").finish();
    assert_eq!(
        e.set_corpus(bad.path().display().to_string()).await,
        Err(ApiError::Invalid {
            field: "corpus_version".into()
        })
    );
    let headless = Builder::minimal();
    headless
        .conn()
        .execute_batch("DROP TABLE chunks_fts")
        .unwrap();
    let headless = headless.finish();
    assert_eq!(
        e.set_corpus(headless.path().display().to_string()).await,
        Err(ApiError::Invalid {
            field: "corpus_incomplete".into()
        })
    );
    assert_eq!(reopened.load(Ordering::Relaxed), 0);
    assert_eq!(home.chosen_corpus(), None);

    let good = fixture();
    // Quotes and spaces from a pasted path do not matter.
    e.set_corpus(format!(" \"{}\" ", good.path().display()))
        .await
        .unwrap();
    assert_eq!(reopened.load(Ordering::Relaxed), 1);
    assert_eq!(
        home.chosen_corpus(),
        Some(good.path().canonicalize().unwrap())
    );
    // Without a file dialog the window falls back to a typed path.
    assert_eq!(e.choose_corpus().await, Err(ApiError::NotImplemented));
}

fn setup(model: &str) -> EndpointSetup {
    EndpointSetup {
        name: "mine".into(),
        base_url: "https://api.example.invalid/v1".into(),
        wire_api: WireApi::Chat,
        model: model.into(),
        host_model: None,
        key: Some(" sk-test ".into()),
    }
}

#[tokio::test]
async fn the_first_run_form_writes_a_valid_endpoints_file_and_the_key_to_the_keychain() {
    let r = rig();
    let e = &r.engine;
    assert!(!e.home.endpoints().exists());
    assert!(!e.chat_configured());

    // Every field is checked and a refusal changes nothing.
    for (bad, field) in [
        (
            EndpointSetup {
                name: " ".into(),
                ..setup("m")
            },
            "name",
        ),
        (
            EndpointSetup {
                base_url: "api.example.invalid".into(),
                ..setup("m")
            },
            "base_url",
        ),
        (setup(""), "model"),
        (setup("two words"), "model"),
        (
            EndpointSetup {
                host_model: Some("a b".into()),
                ..setup("m")
            },
            "host_model",
        ),
    ] {
        assert_eq!(
            e.setup_endpoint(bad).await,
            Err(ApiError::Invalid {
                field: field.into()
            })
        );
    }
    assert!(!e.home.endpoints().exists());

    e.setup_endpoint(EndpointSetup {
        host_model: Some("model-h".into()),
        ..setup("model-c")
    })
    .await
    .unwrap();
    let text = std::fs::read_to_string(e.home.endpoints()).unwrap();
    assert!(!text.contains("sk-test"), "the key never reaches the file");
    let parsed = Endpoints::from_toml(&text).unwrap();
    parsed.validate().unwrap();
    let roles = parsed.roles.unwrap();
    assert_eq!(roles.chat.model, "model-c");
    assert_eq!(roles.host.unwrap().model, "model-h");
    let view = e.endpoints().await.unwrap();
    assert!(view.profiles[0].has_key);
    assert!(e.chat_configured());
    // A fresh process reads the same file back.
    assert_eq!(
        reopen(&r, None)
            .endpoints()
            .await
            .unwrap()
            .roles
            .unwrap()
            .chat
            .model,
        "model-c"
    );

    // Running it again updates the profile and keeps its key when none is given.
    e.setup_endpoint(EndpointSetup {
        key: None,
        ..setup("model-d")
    })
    .await
    .unwrap();
    let view = e.endpoints().await.unwrap();
    assert_eq!(view.profiles.len(), 1);
    assert!(view.profiles[0].has_key);
    assert_eq!(view.roles.unwrap().host, None);
}

#[tokio::test]
async fn history_and_search_show_stored_pictures_without_importing_old_paths() {
    let r = rig();
    let e = &r.engine;
    let direct = e.open_direct(id("amy")).await.unwrap();
    let ch = convert::world_channel(&direct).unwrap();
    let dir = e.home.root().join("old");
    std::fs::create_dir_all(&dir).unwrap();
    let kept = dir.join("kept.png");
    std::fs::write(&kept, b"\x89PNG\r\n\x1a\nold").unwrap();
    let outside = e.home.root().join("private.png");
    std::fs::write(&outside, b"\x89PNG\r\n\x1a\nprivate").unwrap();
    let old = serde_json::json!({
        "file": kept,
        "cites": [{"future": {"evidence": [1, 2]}}],
        "future": {"tags": ["preserve"]}
    });
    {
        let w = e.w();
        let hash = world::picture::put(&w, "image/png", b"\x89PNG\r\n\x1a\nnew").unwrap();
        let say = |text: &str, meta: serde_json::Value, at: i64| {
            world::message::append(&w, ch, &world::Actor::User, text, None, Some(&meta), at)
                .unwrap()
        };
        say("stored", serde_json::json!({ "picture": hash }), 1);
        // The blob is gone from the save.
        say(
            "blob lost",
            serde_json::json!({ "picture": "0".repeat(64) }),
            2,
        );
        // The save can name a readable picture anywhere on this computer.
        let original = say("file kept", old.clone(), 3);
        say(
            "file gone",
            serde_json::json!({ "file": dir.join("none.png") }),
            4,
        );
        std::fs::write(dir.join("page.html"), b"<html>").unwrap();
        say(
            "file junk",
            serde_json::json!({ "file": dir.join("page.html") }),
            5,
        );
        say("file outside", serde_json::json!({ "file": outside }), 6);
        let reply = say("quoted", serde_json::json!({}), 7);
        world::message::set_reply_to(&w, reply, original).unwrap();
    }
    let before = e.w().total_changes();
    let shown = |m: &Message| m.attachment.as_ref().map(|a| a.path.clone());
    let msgs = e.history(direct.clone(), None, 10).await.unwrap();
    let by = |t: &str| msgs.iter().find(|m| m.text == t).unwrap();
    assert!(
        shown(by("stored"))
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(!by("stored").picture_lost);
    assert_eq!(
        (shown(by("blob lost")), by("blob lost").picture_lost),
        (None, true)
    );
    assert!(by("quoted").reply.as_ref().unwrap().has_picture);
    for t in ["file kept", "file gone", "file junk", "file outside"] {
        assert_eq!((shown(by(t)), by(t).picture_lost), (None, true), "{t}");
    }

    // Even when a missing file appears, only an explicit import may read it.
    std::fs::rename(&kept, dir.join("none.png")).unwrap();
    let hits = e.search_messages("file".into()).await.unwrap();
    assert_eq!(hits.len(), 4);
    assert!(
        hits.iter()
            .all(|m| m.attachment.is_none() && m.picture_lost)
    );
    let w = e.w();
    assert_eq!(w.total_changes(), before);
    assert_eq!(world::picture::usage(&w).unwrap().0, 1);
    let row =
        |text| world::message::get(&w, convert::world_message(&by(text).id).unwrap()).unwrap();
    assert_eq!(row("file kept").attachment, Some(old));
    assert_eq!(
        row("file gone").attachment,
        Some(serde_json::json!({ "file": dir.join("none.png") }))
    );
}

#[tokio::test]
async fn storage_usage_counts_each_kind_and_clearing_touches_only_caches() {
    let r = rig();
    let e = &r.engine;
    let home = e.home.clone();
    std::fs::write(home.uploads().join("group.png"), [0u8; 4096]).unwrap();
    std::fs::write(home.root().join("pack.folio"), [0u8; 9216]).unwrap();
    e.media
        .put(
            &media::CacheKey::avatar("https://img.example/a"),
            "png",
            &[0; 1024],
        )
        .unwrap();
    let notice = e
        .store_notice_image(&media::stem(&["notice"]), &[0; 1024])
        .unwrap();
    let speech = media::CacheKey::speech(&profile("reader"), "voice", None, "hi");
    e.media.put(&speech, "mp3", &[0; 3000]).unwrap();
    {
        let w = e.w();
        world::picture::put(&w, "image/png", &[1, 2, 3]).unwrap();
    }

    let of = |u: &StorageUsage, k: StorageKind| {
        u.categories.iter().find(|c| c.kind == k).unwrap().clone()
    };
    let u = e.storage_usage().await.unwrap();
    assert_eq!(
        (
            of(&u, StorageKind::Avatars).kb,
            of(&u, StorageKind::Avatars).files
        ),
        (2, 2)
    );
    assert_eq!(of(&u, StorageKind::Audio).kb, 3);
    assert_eq!(of(&u, StorageKind::Uploads).kb, 4);
    assert_eq!(of(&u, StorageKind::Corpus).kb, 9);
    assert!(!of(&u, StorageKind::Corpus).clearable && !of(&u, StorageKind::Saves).clearable);
    assert_eq!((u.pictures, u.picture_kb), (1, 1));
    let save_file = std::fs::metadata(home.world().unwrap()).unwrap().len();
    assert_eq!(u.saves.len(), 1);
    assert!(u.saves[0].current && u64::from(u.saves[0].kb) * 1024 >= save_file);
    assert_eq!(u.total_kb, u.categories.iter().map(|c| c.kb).sum::<u32>());
    assert_eq!(
        u64::from(u.cache_limit_kb),
        e.params.media.cache_bytes().div_ceil(1024)
    );

    // A kind that is not a cache refuses the whole request.
    assert_eq!(
        e.clear_storage(vec![StorageKind::Audio, StorageKind::Saves])
            .await,
        Err(ApiError::Invalid {
            field: "categories".into()
        })
    );
    assert_eq!(
        of(&e.storage_usage().await.unwrap(), StorageKind::Audio).kb,
        3
    );

    let after = e
        .clear_storage(vec![StorageKind::Avatars, StorageKind::Audio])
        .await
        .unwrap();
    assert_eq!(
        of(&after, StorageKind::Avatars).kb + of(&after, StorageKind::Audio).kb,
        0
    );
    assert!(
        !notice.exists(),
        "composite avatars go with their source portraits"
    );
    assert_eq!(of(&after, StorageKind::Uploads).kb, 4);
    assert_eq!(of(&after, StorageKind::Corpus).kb, 9);
    assert_eq!(after.pictures, 1, "pictures inside the save stay");
    assert!(home.world().unwrap().is_file() && home.root().join("pack.folio").is_file());
}

#[tokio::test]
async fn rewriting_a_save_is_refused_while_another_process_has_it_open() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    let file = e.home.save_path("default");
    let other = reopen(&r, None);

    // Encrypting, re-keying and decrypting replace the file; so do rename and delete.
    assert_eq!(
        e.set_password(None, Some("one".into())).await,
        Err(ApiError::OpenElsewhere)
    );
    assert!(!world::cipher::is_encrypted(&file));
    assert_eq!(
        e.rename_save("default".into(), "moved".into()).await,
        Err(ApiError::OpenElsewhere)
    );
    assert!(file.is_file());
    crate::saves::create(&e.home, "spare").unwrap();
    let spare = other.save.lock().unwrap().clone();
    assert_eq!(spare, "default");
    other.switch_save("spare".into()).await.unwrap();
    assert_eq!(
        e.delete_save("spare".into()).await,
        Err(ApiError::OpenElsewhere)
    );
    // The refusal leaves this process's own hold and detection as they were.
    assert!(!e.check_open_file());
    // Once the other has left the save, the step goes through.
    e.set_password(None, Some("one".into())).await.unwrap();
    assert!(world::cipher::is_encrypted(&file));
    assert!(!e.check_open_file());
    // And now the other cannot take the save back while it is being rewritten, but can
    // after: the shared hold is back once the step ends.
    assert_eq!(
        e.set_password(Some("one".into()), Some("two".into())).await,
        Ok(())
    );
    other.unlock("default".into(), "two".into()).await.unwrap();
    other.switch_save("default".into()).await.unwrap();
    assert_eq!(
        e.set_password(Some("two".into()), None).await,
        Err(ApiError::OpenElsewhere)
    );
    drop(other);
    e.set_password(Some("two".into()), None).await.unwrap();
    assert!(!world::cipher::is_encrypted(&file));
    e.delete_save("spare".into()).await.unwrap();
    assert!(!e.home.save_path("spare").exists());
    assert!(!crate::lock::lock_path(&e.home.save_path("spare")).exists());
}

#[tokio::test]
async fn losing_the_save_lock_detaches_writers_until_reopened() {
    let r = rig();
    let e = &r.engine;
    let name = e.open_save();
    e.held.lock().unwrap().take();
    let in_flight = e.active_save().unwrap();
    assert!(e.check_open_file());
    assert!(e.elsewhere.load(Ordering::Relaxed));
    assert_eq!(e.set_tier(Tier::High).await, Err(ApiError::Locked));
    // Replacement can invalidate an existing lease, but cannot redirect it.
    assert!(in_flight.set_tier_impl(Tier::High).is_err());
    assert_eq!(e.switch_save(name.clone()).await, Err(ApiError::Busy));
    drop(in_flight);
    e.switch_save(name).await.unwrap();
    assert!(!e.check_open_file());
}

#[tokio::test]
#[cfg_attr(
    windows,
    ignore = "Windows refuses to rename or replace a file SQLite has open"
)]
async fn a_save_replaced_by_another_process_is_noticed_and_never_written_again() {
    let r = rig();
    let e = &r.engine;
    name_user(e, "Ada").await;
    let file = e.home.save_path("default");
    assert!(!e.check_open_file());
    assert!(!e.app_status().await.unwrap().changed_elsewhere);

    // A process that ignores the lock encrypts the save by swapping a new file in.
    let part = e.home.saves().join("swap.part");
    std::fs::copy(&file, &part).unwrap();
    world::cipher::encrypt(&part, "secret").unwrap();
    std::fs::rename(&part, &file).unwrap();
    r.events.take();

    assert_eq!(e.poll_external().unwrap(), 0);
    let status = e.app_status().await.unwrap();
    assert!(status.changed_elsewhere && !status.locked);
    assert!(
        r.events.take().iter().any(
            |ev| matches!(ev, Event::WorldChanged(w) if w.changes.contains(&WorldChange::Save))
        )
    );
    // Announced once, and what is written now does not reach the file.
    assert_eq!(e.poll_external().unwrap(), 0);
    assert!(r.events.take().is_empty());
    let before = std::fs::read(&file).unwrap();
    assert_eq!(
        e.update_settings(Settings {
            user_name: Some("Eve".into()),
            ..e.settings().await.unwrap()
        })
        .await,
        Err(ApiError::Locked)
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(
        e.set_password(None, Some("x".into())).await,
        Err(ApiError::Locked)
    );

    // Reopening finds it encrypted and asks for the password; the lock is held again.
    e.switch_save("default".into()).await.unwrap();
    let status = e.app_status().await.unwrap();
    assert!(status.locked && !status.changed_elsewhere);
    e.unlock("default".into(), "secret".into()).await.unwrap();
    assert_eq!(
        e.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
    assert_eq!(
        reopen(&r, Some("secret"))
            .rename_save("default".into(), "x".into())
            .await,
        Err(ApiError::OpenElsewhere)
    );
}

#[tokio::test]
#[cfg_attr(
    windows,
    ignore = "Windows refuses to rename or replace a file SQLite has open"
)]
async fn a_renamed_or_deleted_save_is_noticed_too() {
    let r = rig();
    let e = &r.engine;
    let file = e.home.save_path("default");
    std::fs::rename(&file, e.home.save_path("elsewhere")).unwrap();
    assert!(e.check_open_file());
    // Gone: reopening says so, and the other saves stay available.
    assert_eq!(
        e.switch_save("default".into()).await,
        Err(ApiError::NotFound)
    );
    crate::saves::create(&e.home, "spare").unwrap();
    e.switch_save("spare".into()).await.unwrap();
    assert!(!e.app_status().await.unwrap().changed_elsewhere);
    assert!(!e.check_open_file());
    std::fs::remove_file(e.home.save_path("spare")).unwrap();
    assert!(e.check_open_file());
}

#[tokio::test]
async fn only_plain_web_addresses_go_to_the_browser() {
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = opened.clone();
    let folio = fixture();
    let home = temp_home();
    home.create().unwrap();
    drop(world::World::open(home.save_path("default")).unwrap());
    let ports = Ports {
        open_url: Some(Arc::new(move |u: &str| seen.lock().unwrap().push(u.into()))),
        ..Ports::default()
    };
    let e = Engine::open(home, Some(folio.path().to_path_buf()), ports).unwrap();
    e.open_external("https://wiki.example/Story_1".into())
        .await
        .unwrap();
    for bad in [
        "file:///etc/passwd",
        "-a Calculator",
        "javascript:alert(1)",
        "https://x.example/a b",
        "",
    ] {
        assert!(
            matches!(
                e.open_external(bad.into()).await,
                Err(ApiError::Invalid { .. })
            ),
            "{bad}"
        );
    }
    assert_eq!(*opened.lock().unwrap(), ["https://wiki.example/Story_1"]);
    // No browser wired (the terminal, tests): nothing to open with.
    let r = rig();
    assert_eq!(
        r.engine
            .open_external("https://wiki.example/x".into())
            .await,
        Err(ApiError::NotImplemented)
    );
}

fn release(tag: &str) -> Arc<Net> {
    let body = format!(
        r#"{{"tag_name":"{tag}","html_url":"https://github.com/alkalimc/sermo-chat/releases/tag/{tag}"}}"#
    );
    Arc::new(Net(Some(body.into_bytes()), Mutex::new(0)))
}

#[tokio::test]
async fn app_info_comes_from_the_build() {
    let info = rig().engine.app_info().await.unwrap();
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.author, "alkalimc");
    assert_eq!(
        info.author_url.as_deref(),
        Some("https://github.com/alkalimc")
    );
    assert_eq!(info.repository, "https://github.com/alkalimc/sermo-chat");
    assert_eq!(info.license, "Apache-2.0");
}

#[tokio::test]
async fn the_corpus_credit_comes_from_its_manifest_and_only_links_https() {
    let open = |credits: Option<&str>| {
        let mut b = Builder::new();
        if let Some(c) = credits {
            b = b.manifest("credits", c);
        }
        let folio = b.finish();
        let home = temp_home();
        home.create().unwrap();
        drop(world::World::open(home.save_path("default")).unwrap());
        let e = Engine::open(home, Some(folio.path().to_path_buf()), Ports::default()).unwrap();
        (e, folio)
    };
    let (e, _f) = open(Some(
        r#"{"by":"someone","url":"https://example.org/me","project":"https://example.org/corpus",
            "licence":"CC BY-NC-SA 4.0"}"#,
    ));
    let c = e.app_info().await.unwrap().corpus_credits.unwrap();
    assert_eq!(c.by.as_deref(), Some("someone"));
    assert_eq!(c.url.as_deref(), Some("https://example.org/me"));
    assert_eq!(c.project.as_deref(), Some("https://example.org/corpus"));
    assert_eq!(c.licence.as_deref(), Some("CC BY-NC-SA 4.0"));
    // The app's own repository is not repeated as the corpus's project.
    for url in [
        "https://github.com/alkalimc/sermo-chat/",
        "https://github.com/alkalimc/dramatis",
    ] {
        let (e, _f) = open(Some(&format!(r#"{{"by":"someone","project":"{url}"}}"#)));
        let c = e.app_info().await.unwrap().corpus_credits.unwrap();
        assert_eq!(c.by.as_deref(), Some("someone"));
        assert_eq!(c.project, None);
    }
    // A link that is not https is dropped, the rest stays.
    let (e, _f) = open(Some(r#"{"by":"someone","url":"http://example.org"}"#));
    let c = e.app_info().await.unwrap().corpus_credits.unwrap();
    assert_eq!((c.by.as_deref(), c.url), (Some("someone"), None));
    // Absent, empty, or the wrong shape: no credit, and the corpus still opens.
    for credits in [
        None,
        Some("{}"),
        Some(r#"{"by":"  "}"#),
        Some("[1]"),
        Some(r#"{"by":3}"#),
    ] {
        let (e, _f) = open(credits);
        assert_eq!(
            e.app_info().await.unwrap().corpus_credits,
            None,
            "{credits:?}"
        );
        assert!(matches!(
            e.app_status().await.unwrap().corpus,
            CorpusState::Loaded { .. }
        ));
    }
}

#[tokio::test]
async fn the_update_check_asks_at_most_once_a_day() {
    let net = release("v99.0.0");
    let r = rig_with(net.clone());
    let e = &r.engine;
    // Off until the user is asked and says yes: an automatic check asks nobody.
    let none = e.update_status().await.unwrap();
    assert!(!none.newer && none.latest.is_none() && !none.auto && !none.asked);
    assert!(e.check_update(false).await.unwrap().latest.is_none());
    assert_eq!(*net.1.lock().unwrap(), 0);
    e.set_auto_update_check(true).await.unwrap();
    assert!(e.update_status().await.unwrap().asked);

    let s = e.check_update(false).await.unwrap();
    assert_eq!(s.latest.as_deref(), Some("99.0.0"));
    assert!(s.newer && s.checked_at.is_some());
    assert_eq!(
        s.url.as_deref(),
        Some("https://github.com/alkalimc/sermo-chat/releases/tag/v99.0.0")
    );
    // The result is kept: the same status comes back without asking again.
    assert_eq!(e.update_status().await.unwrap(), s);
    assert_eq!(e.check_update(false).await.unwrap(), s);
    assert_eq!(*net.1.lock().unwrap(), 1);
    // "Check now" always asks.
    e.check_update(true).await.unwrap();
    assert_eq!(*net.1.lock().unwrap(), 2);
    // A result older than a day is asked for again.
    let mut old = e.home.update_cache().unwrap();
    old.at_ms -= crate::update::INTERVAL_MS;
    e.home.set_update_cache(&old).unwrap();
    e.check_update(false).await.unwrap();
    assert_eq!(*net.1.lock().unwrap(), 3);
}

#[tokio::test]
async fn plugins_are_listed_off_and_can_be_turned_on_and_off() {
    let r = rig_with(release("v99.0.0"));
    let e = &r.engine;
    assert!(e.plugins().await.unwrap().is_empty());
    let dir = e.home.plugins();
    std::fs::create_dir_all(dir.join("demo")).unwrap();
    std::fs::write(
        dir.join("demo/plugin.toml"),
        "name = \"demo\"\nversion = \"1\"\nprotocol = 1\ncommand = [\"x\"]\nhooks = [\"prompt\"]\n[[tools]]\nname = \"t\"\ndescription = \"d\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("broken")).unwrap();
    std::fs::write(dir.join("broken/plugin.toml"), "name = \"other\"").unwrap();
    let list = e.plugins().await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "broken");
    assert!(list[0].problem.is_some() && !list[0].enabled);
    assert_eq!(list[1].tools, vec!["demo__t"]);
    assert_eq!(list[1].hooks, vec!["prompt"]);
    // Off until turned on.
    assert!(!list[1].enabled);
    e.set_plugin_enabled("demo".into(), true, vec!["hook:prompt".into()])
        .await
        .unwrap();
    let listed = &e.plugins().await.unwrap()[1];
    assert!(listed.enabled);
    assert_eq!(listed.requested, ["hook:prompt", "tool:t:all"]);
    assert_eq!(listed.granted, ["hook:prompt"]);
    e.set_plugin_enabled("demo".into(), false, vec![])
        .await
        .unwrap();
    assert!(!e.plugins().await.unwrap()[1].enabled);
    assert!(matches!(
        e.set_plugin_enabled("broken".into(), true, vec![]).await,
        Err(ApiError::Invalid { .. })
    ));
    assert!(matches!(
        e.set_plugin_enabled("nope".into(), true, vec![]).await,
        Err(ApiError::NotFound)
    ));
}

#[tokio::test]
async fn the_off_switch_stops_automatic_checks_only() {
    let net = release("v99.0.0");
    let r = rig_with(net.clone());
    let e = &r.engine;
    e.set_auto_update_check(false).await.unwrap();
    assert!(!e.home.auto_update_check());
    let s = e.check_update(false).await.unwrap();
    assert!(!s.auto && s.asked && s.latest.is_none());
    assert_eq!(*net.1.lock().unwrap(), 0);
    assert!(e.check_update(true).await.unwrap().newer);
    assert_eq!(*net.1.lock().unwrap(), 1);
    e.set_auto_update_check(true).await.unwrap();
    assert!(e.update_status().await.unwrap().auto);
}

#[tokio::test]
async fn an_update_is_not_newer_when_it_is_the_running_version_and_a_failure_keeps_the_last_result()
{
    let same = release(&format!("v{}", env!("CARGO_PKG_VERSION")));
    let r = rig_with(same);
    let s = r.engine.check_update(true).await.unwrap();
    assert!(!s.newer && s.latest.as_deref() == Some(env!("CARGO_PKG_VERSION")));

    // Offline, a rate-limited answer or a reply that is not a release: an error, and the
    // stored result stays.
    for net in [
        Arc::new(Net(None, Mutex::new(0))),
        Arc::new(Net(
            Some(b"{\"message\":\"rate limit\"}".to_vec()),
            Mutex::new(0),
        )),
    ] {
        let failing = rig_with(net);
        failing
            .engine
            .home
            .set_update_cache(&r.engine.home.update_cache().unwrap())
            .unwrap();
        let before = failing.engine.update_status().await.unwrap();
        assert!(matches!(
            failing.engine.check_update(true).await,
            Err(ApiError::Endpoint { .. })
        ));
        assert_eq!(failing.engine.update_status().await.unwrap(), before);
    }
}

/// Write another version record into the save `name`, as if another build had last opened it.
fn record(e: &Engine, name: &str, app: &str, pack: Option<(&str, &str)>) {
    let w = world::World::open(e.home.save_path(name)).unwrap();
    world::meta::write(&w, app, pack).unwrap();
}

#[tokio::test]
async fn a_save_opened_by_other_versions_is_reported_and_recorded_only_when_loaded() {
    use api::views::VersionChange::*;
    let r = rig();
    let e = &r.engine;
    // The save open now was recorded at the start: nothing to say about it.
    let own = e.check_save("default".into()).await.unwrap();
    assert!(own.changes.is_empty());
    assert_eq!(own.saved.app.as_deref(), Some(crate::update::VERSION));
    assert_eq!(own.saved, own.running);

    e.new_save("old".into()).await.unwrap();
    record(e, "old", "0.9.0", Some(("fixture", "0.1")));
    let check = e.check_save("old".into()).await.unwrap();
    assert_eq!(check.changes, [OlderApp, OtherPackVersion]);
    assert_eq!(check.saved.app.as_deref(), Some("0.9.0"));
    assert_eq!(check.running.app.as_deref(), Some(crate::update::VERSION));

    e.new_save("far".into()).await.unwrap();
    record(e, "far", "99.0.0", Some(("another", "7")));
    assert_eq!(
        e.check_save("far".into()).await.unwrap().changes,
        [NewerApp, OtherPack]
    );

    // Looking changes nothing; loading records the running versions.
    let peek = |name: &str| world::meta::peek(e.home.save_path(name), None).unwrap();
    assert_eq!(peek("old").app.as_deref(), Some("0.9.0"));
    e.switch_save("old".into()).await.unwrap();
    assert_eq!(peek("old").app.as_deref(), Some(crate::update::VERSION));
    assert_eq!(peek("old").pack.as_deref(), Some("fixture"));
    assert!(e.check_save("old".into()).await.unwrap().changes.is_empty());

    assert_eq!(e.check_save("nope".into()).await, Err(ApiError::NotFound));
}

/// Set the schema number a save's file carries, as if another release had written it.
fn set_schema(path: &std::path::Path, schema: i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.pragma_update(None, "user_version", schema).unwrap();
}

#[tokio::test]
async fn a_save_from_a_newer_schema_is_reported_and_refused() {
    use api::views::{SaveState, VersionChange::NewerSchema};
    let r = rig();
    let e = &r.engine;
    e.new_save("future".into()).await.unwrap();
    set_schema(&e.home.save_path("future"), world::SCHEMA_VERSION + 1);
    let check = e.check_save("future".into()).await.unwrap();
    assert_eq!((check.changes, check.command), (vec![NewerSchema], None));
    assert_eq!(
        e.switch_save("future".into()).await,
        Err(ApiError::NewerSave)
    );
    let card = e
        .saves()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.name == "future")
        .unwrap();
    assert_eq!(card.state, SaveState::Newer);
    assert_eq!(
        e.app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
}

#[tokio::test]
async fn a_start_on_a_save_of_other_versions_waits_at_the_picker_and_writes_nothing() {
    let r = rig();
    record(&r.engine, "default", "0.9.0", None);
    let before = std::fs::read(r.engine.home().save_path("default")).unwrap();

    let started = reopen(&r, None);
    let status = started.app_status().await.unwrap();
    assert_eq!(status.save, None, "no save is open until the user chooses");
    assert!(!status.locked);
    assert_eq!(
        std::fs::read(started.home().save_path("default")).unwrap(),
        before
    );
    let check = started.check_save("default".into()).await.unwrap();
    assert_eq!(check.changes, [api::views::VersionChange::OlderApp]);

    started.switch_save("default".into()).await.unwrap();
    assert_eq!(
        started.app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
    assert!(reopen(&r, None).app_status().await.unwrap().save.is_some());
}

#[tokio::test]
async fn a_save_of_an_earlier_release_is_marked_and_is_never_opened_or_changed() {
    use api::views::{SaveState, VersionChange::NeedsMigration};
    let r = rig();
    let e = &r.engine;
    e.new_save("legacy".into()).await.unwrap();
    let path = e.home.save_path("legacy");
    set_schema(&path, 7);
    let before = std::fs::read(&path).unwrap();
    let command = format!("sermo-migrate {} --in-place", path.display());

    let check = e.check_save("legacy".into()).await.unwrap();
    assert_eq!(check.changes, [NeedsMigration]);
    assert_eq!(check.saved.schema, 7);
    assert_eq!(check.command.as_deref(), Some(command.as_str()));
    assert_eq!(
        e.switch_save("legacy".into()).await,
        Err(ApiError::NeedsMigration {
            command: command.clone()
        })
    );
    // Its card says so, with what the file records, and the app is where it was.
    let card = e
        .saves()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.name == "legacy")
        .unwrap();
    assert_eq!(card.state, SaveState::NeedsMigration);
    assert_eq!(card.command.as_deref(), Some(command.as_str()));
    assert_eq!(card.stamp.unwrap().schema, 7);
    assert_eq!(
        e.app_status().await.unwrap().save.as_deref(),
        Some("default")
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "not one byte changed"
    );

    // A start that finds it as the save to open waits at the picker as well.
    e.home.set_current_save("legacy").unwrap();
    let started = reopen(&r, None);
    assert_eq!(started.app_status().await.unwrap().save, None);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn the_cards_show_each_saves_versions_and_a_locked_one_shows_nothing_until_unlocked() {
    use api::views::SaveState;
    let r = rig();
    let e = &r.engine;
    e.new_save("pack".into()).await.unwrap();
    record(e, "pack", "0.9.0", Some(("fixture", "0.1")));
    e.new_save("sealed".into()).await.unwrap();
    e.switch_save("sealed".into()).await.unwrap();
    e.set_password(None, Some("pw".into())).await.unwrap();
    e.switch_save("default".into()).await.unwrap();
    let card = |all: &[api::views::SaveInfo], name: &str| {
        all.iter().find(|s| s.name == name).unwrap().clone()
    };

    let all = e.saves().await.unwrap();
    let own = card(&all, "default");
    assert_eq!(own.state, SaveState::Ready);
    let stamp = own.stamp.unwrap();
    assert_eq!(stamp.schema, world::SCHEMA_VERSION as u32);
    assert_eq!(stamp.app.as_deref(), Some(crate::update::VERSION));
    let other = card(&all, "pack").stamp.unwrap();
    assert_eq!(
        (
            other.app.as_deref(),
            other.pack.as_deref(),
            other.pack_version.as_deref()
        ),
        (Some("0.9.0"), Some("fixture"), Some("0.1"))
    );

    // The password was entered here to encrypt it, so it is known; a restart forgets it.
    assert_eq!(card(&all, "sealed").state, SaveState::Ready);
    let fresh = reopen(&r, None);
    let sealed = card(&fresh.saves().await.unwrap(), "sealed");
    assert_eq!(
        (sealed.state, sealed.stamp, sealed.encrypted),
        (SaveState::Locked, None, true)
    );
    fresh.unlock("sealed".into(), "pw".into()).await.unwrap();
    let sealed = card(&fresh.saves().await.unwrap(), "sealed");
    assert_eq!(sealed.state, SaveState::Ready);
    assert!(sealed.stamp.is_some());
}

#[tokio::test]
async fn unlocking_a_save_of_other_versions_goes_to_the_picker_instead_of_opening_it() {
    let r = rig();
    r.engine
        .set_password(None, Some("pw".into()))
        .await
        .unwrap();
    {
        let w = world::World::open_with(r.engine.home().save_path("default"), Some("pw")).unwrap();
        world::meta::write(&w, "0.9.0", None).unwrap();
    }
    let started = reopen(&r, None);
    assert!(started.app_status().await.unwrap().locked);
    assert_eq!(
        started.unlock("default".into(), "bad".into()).await,
        Err(ApiError::WrongPassword)
    );
    started.unlock("default".into(), "pw".into()).await.unwrap();
    let status = started.app_status().await.unwrap();
    assert_eq!((status.save, status.locked), (None, false));
    let check = started.check_save("default".into()).await.unwrap();
    assert_eq!(check.changes, [api::views::VersionChange::OlderApp]);
    started.switch_save("default".into()).await.unwrap();
    assert!(
        started
            .check_save("default".into())
            .await
            .unwrap()
            .changes
            .is_empty()
    );
}

/// Records the networks it is told to use; the engine's other fetches are not the point.
#[derive(Default)]
struct RecNet {
    seen: Mutex<Vec<NetworkSetting>>,
    refuse: AtomicBool,
}

#[async_trait]
impl NetPort for RecNet {
    async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
        Err("offline".into())
    }
    async fn reachable(&self, _: &str) -> bool {
        false
    }
    fn set_network(&self, setting: &NetworkSetting) -> Result<(), String> {
        if self.refuse.load(Ordering::Relaxed) {
            return Err("refused".into());
        }
        self.seen.lock().unwrap().push(setting.clone());
        Ok(())
    }
}

fn manual(proxy: &str) -> NetworkSetting {
    NetworkSetting {
        mode: NetworkMode::Manual,
        proxy: proxy.into(),
        username: " me ".into(),
        no_proxy: "localhost, .corp".into(),
    }
}

#[tokio::test]
async fn the_network_choice_is_checked_applied_at_once_and_kept_without_its_password() {
    let net = Arc::new(RecNet::default());
    let keys = Arc::new(MemoryKeys::default());
    let home = temp_home();
    let ports = Ports {
        net: net.clone(),
        keys: keys.clone(),
        ..Ports::default()
    };
    let e = Engine::open(home.clone(), None, ports).unwrap();
    // Nothing chosen: the system's way, no password.
    let view = e.network().await.unwrap();
    assert_eq!(view.setting.mode, NetworkMode::System);
    assert!(!view.has_password);

    for (bad, field) in [
        (manual(""), "proxy"),
        (manual("proxy.example:8080"), "proxy"),
        (manual("ftp://proxy.example:8080"), "proxy"),
        (manual("http://user:pw@proxy.example:8080"), "proxy"),
        (manual("http://proxy.example:99999"), "proxy"),
        (manual("http://proxy.example/path"), "proxy"),
        (manual("http://"), "proxy"),
        (manual("http://[::1"), "proxy"),
        (
            NetworkSetting {
                username: "a:b".into(),
                ..manual("http://p.example:1")
            },
            "username",
        ),
    ] {
        assert_eq!(
            e.set_network(bad, Some("pw".into())).await,
            Err(ApiError::Invalid {
                field: field.into()
            })
        );
    }
    // None of that reached the transport, the keychain or the file.
    assert!(net.seen.lock().unwrap().is_empty());
    assert!(!keys.has(api::port::PROXY_ACCOUNT) && !home.root().join("network.toml").exists());

    for good in [
        "http://127.0.0.1:7890",
        "https://proxy.example",
        "socks5://10.0.0.2:1080/",
        "socks5h://[::1]:1080",
    ] {
        e.set_network(manual(good), None).await.unwrap();
    }
    e.set_network(manual("http://127.0.0.1:7890"), Some("s3cret".into()))
        .await
        .unwrap();
    let seen = net.seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(seen.username, "me");
    assert_eq!(seen.no_proxy, "localhost, .corp");
    let view = e.network().await.unwrap();
    assert_eq!(view.setting, seen);
    assert!(view.has_password);
    // The password lives in the keychain only: not in the file, not in the view.
    let file = std::fs::read_to_string(home.root().join("network.toml")).unwrap();
    assert!(
        !file.contains("s3cret") && file.contains("127.0.0.1:7890"),
        "{file}"
    );
    assert!(!format!("{view:?}").contains("s3cret"));

    // A refusal from the transport changes nothing that was kept.
    net.refuse.store(true, Ordering::Relaxed);
    assert_eq!(
        e.set_network(manual("http://other.example:1"), None).await,
        Err(ApiError::Invalid {
            field: "proxy".into()
        })
    );
    assert_eq!(e.network().await.unwrap().setting, seen);
    // Going direct keeps the proxy typed, for the way back; an empty password removes it.
    net.refuse.store(false, Ordering::Relaxed);
    let direct = NetworkSetting {
        mode: NetworkMode::Direct,
        ..seen.clone()
    };
    e.set_network(direct, Some(String::new())).await.unwrap();
    let view = e.network().await.unwrap();
    assert_eq!(view.setting.mode, NetworkMode::Direct);
    assert_eq!(view.setting.proxy, "http://127.0.0.1:7890");
    assert!(!view.has_password);
    // A later process reads the same choice from the home.
    assert_eq!(home.network(), view.setting);
    std::fs::remove_dir_all(home.root()).unwrap();
}

/// Answers every test with a fixed outcome and notes what it was asked.
struct Probing(Mutex<Vec<(String, String)>>);

#[async_trait]
impl api::port::LlmPort for Probing {
    async fn models(&self, _: &Profile) -> ApiResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn voices(&self, _: &Profile, _: &str) -> ApiResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn probe(&self, profile: &Profile, model: &str) -> ApiResult<EndpointTest> {
        self.0
            .lock()
            .unwrap()
            .push((profile.name.clone(), model.to_owned()));
        Ok(EndpointTest {
            ok: true,
            latency_ms: 12,
            reply: "ready".into(),
            failure: None,
            detail: String::new(),
        })
    }
    async fn speech(
        &self,
        profile: &Profile,
        model: &str,
        _: Option<&str>,
        _: &str,
    ) -> ApiResult<api::port::Speech> {
        self.0
            .lock()
            .unwrap()
            .push((profile.base_url.clone(), model.to_owned()));
        Ok(api::port::Speech {
            bytes: profile.base_url.as_bytes().to_vec(),
            ext: "mp3".into(),
        })
    }
}

#[tokio::test]
async fn changing_the_speech_endpoint_invalidates_cached_audio() {
    let llm = Arc::new(Probing(Mutex::default()));
    let mut r = rig();
    r.engine.ports.llm = llm.clone();
    let e = &r.engine;
    let mut p = profile("reader");
    e.add_profile(p.clone()).await.unwrap();
    for kind in [RoleKind::Chat, RoleKind::Tts] {
        e.set_role(kind, Some(chat_role("reader"))).await.unwrap();
    }
    let ch = e.open_direct(id("amy")).await.unwrap();
    terminal_says(e, &ch, "hello");
    let mid = e.history_impl(&ch, None, 1).unwrap().pop().unwrap().id;
    let old = e.tts_play(mid.clone()).await.unwrap();
    assert_eq!(e.tts_play(mid.clone()).await.unwrap(), old);
    p.base_url = "http://127.0.0.1:1/other".into();
    e.update_profile(p.name.clone(), p.clone()).await.unwrap();
    let new = e.tts_play(mid).await.unwrap();
    assert_ne!(new, old);
    assert_eq!(std::fs::read_to_string(new.path).unwrap(), p.base_url);
    assert_eq!(llm.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_endpoint_test_needs_a_saved_profile_and_a_model_and_changes_nothing() {
    let llm = Arc::new(Probing(Mutex::default()));
    let home = temp_home();
    let ports = Ports {
        llm: llm.clone(),
        ..Ports::default()
    };
    let e = Engine::open(home.clone(), None, ports).unwrap();
    assert_eq!(
        e.test_endpoint("mine".into(), "m".into()).await,
        Err(ApiError::NotFound)
    );
    e.setup_endpoint(setup("m1")).await.unwrap();
    let before = std::fs::read(home.endpoints()).unwrap();
    for model in ["", "  ", "two words"] {
        assert_eq!(
            e.test_endpoint("mine".into(), model.into()).await,
            Err(ApiError::Invalid {
                field: "model".into()
            })
        );
    }
    let got = e.test_endpoint("mine".into(), " m1 ".into()).await.unwrap();
    assert!(got.ok && got.latency_ms == 12 && got.reply == "ready");
    assert_eq!(
        *llm.0.lock().unwrap(),
        [("mine".to_string(), "m1".to_string())]
    );
    // A test writes nothing: the endpoints file is as it was.
    assert_eq!(std::fs::read(home.endpoints()).unwrap(), before);
    std::fs::remove_dir_all(home.root()).unwrap();
}

#[tokio::test]
async fn moving_the_home_copies_or_starts_empty_keeps_the_old_one_and_asks_for_a_reopen() {
    let reopened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reopened.clone();
    let base = std::env::temp_dir().join(format!("sermo-relocate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (old, config) = (base.join("old"), base.join("config"));
    let ports = Ports {
        restart: Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }),
        ..Ports::default()
    };
    let home = Home::with_pointer(&old, &config);
    home.create().unwrap();
    drop(world::World::open(home.save_path("default")).unwrap());
    std::fs::write(home.endpoints(), "# mine").unwrap();
    let e = Engine::open(home.clone(), None, ports.clone()).unwrap();
    let pointer = |c: &std::path::Path| std::fs::read_to_string(c.join("home")).ok();

    let there = base.join("elsewhere");
    let shown = e.home_location().await.unwrap();
    assert!(shown.can_change && shown.source == HomeSource::Default && shown.unavailable.is_none());
    // A path that is not absolute, or is inside the folder in use, is no place to move to.
    for bad in ["relative", "", old.join("inside").to_str().unwrap()] {
        assert_eq!(
            e.set_home_location(Some(bad.into()), HomeData::Copy).await,
            Err(ApiError::Invalid {
                field: "path".into()
            })
        );
    }
    assert_eq!(pointer(&config), None);

    e.set_home_location(Some(there.display().to_string()), HomeData::Copy)
        .await
        .unwrap();
    assert_eq!(reopened.load(Ordering::Relaxed), 1);
    assert_eq!(pointer(&config).as_deref(), Some(there.to_str().unwrap()));
    assert!(there.join("saves/default.sqlite").is_file());
    assert_eq!(
        std::fs::read_to_string(there.join("endpoints.toml")).unwrap(),
        "# mine"
    );
    // The old folder is whole.
    assert!(old.join("saves/default.sqlite").is_file() && old.join("endpoints.toml").is_file());
    // The next start is there, and the app says so.
    let next = Home::locate(Some(config.clone()));
    assert_eq!(next.root(), there);
    assert_eq!(
        Engine::open(next, None, ports.clone())
            .unwrap()
            .home_location()
            .await
            .unwrap()
            .source,
        HomeSource::Chosen
    );

    // Copying onto files already there is refused and changes nothing.
    assert_eq!(
        e.set_home_location(Some(there.display().to_string()), HomeData::Copy)
            .await,
        Err(ApiError::Exists)
    );
    // Starting empty somewhere else leaves the old data where it is.
    let blank = base.join("blank");
    e.set_home_location(Some(blank.display().to_string()), HomeData::Empty)
        .await
        .unwrap();
    assert_eq!(pointer(&config).as_deref(), Some(blank.to_str().unwrap()));
    assert!(std::fs::read_dir(&blank).unwrap().next().is_none());
    // Back to the default removes the pointer and writes nothing there.
    e.set_home_location(None, HomeData::Empty).await.unwrap();
    assert_eq!(pointer(&config), None);

    // A home that is fixed from outside cannot be moved by the app.
    let fixed = Engine::open(Home::new(base.join("fixed")), None, ports).unwrap();
    assert!(!fixed.home_location().await.unwrap().can_change);
    assert_eq!(
        fixed
            .set_home_location(Some(there.display().to_string()), HomeData::Empty)
            .await,
        Err(ApiError::Invalid {
            field: "home".into()
        })
    );
    assert_eq!(
        fixed.choose_home_folder().await,
        Err(ApiError::NotImplemented)
    );
    // Windows will not remove a folder while a save in it is open.
    drop((fixed, e));
    std::fs::remove_dir_all(&base).unwrap();
}

/// Only what a corpus must have: units and their lexical index.
fn minimal_fixture() -> TempFolio {
    let mut b = Builder::minimal();
    for (id, page, text) in [
        ("m1", "Harbour", "The lantern burns at the harbour"),
        ("m2", "Harbour", "Boats return before the tide"),
        ("m3", "Cape", "A quiet lantern on the cape"),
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

#[tokio::test]
async fn a_corpus_of_only_the_required_parts_runs_every_screen() {
    let r = rig_over(minimal_fixture(), Arc::new(Offline), "");
    let e = &r.engine;
    let status = e.app_status().await.unwrap();
    assert!(
        matches!(status.corpus, CorpusState::Loaded { .. }),
        "{:?}",
        status.corpus
    );

    // No roster, nobody waiting, no first-run picks, no pictures, no credits.
    assert!(
        e.roster()
            .await
            .unwrap()
            .groups
            .iter()
            .all(|g| g.rows.is_empty())
    );
    assert!(e.digest().await.unwrap().items.is_empty());
    assert!(e.coldstart().await.unwrap().is_empty());
    assert_eq!(e.host_avatar().await.unwrap(), None);
    assert_eq!(e.user_avatar().await.unwrap(), None);
    let info = e.app_info().await.unwrap();
    assert!(info.corpus_credits.is_none() && info.corpus_version.is_none());
    assert_eq!(e.tts_voices().await.unwrap(), Vec::<String>::new());
    assert!(e.wording().await.unwrap().entries.is_empty());
    e.clock().await.unwrap();

    // The library reads and searches without anyone to speak.
    assert_eq!(e.corpus_templates().await.unwrap(), ["note"]);
    let found = e
        .search_corpus("lantern".into(), vec![], vec![])
        .await
        .unwrap();
    assert_eq!(found.hits.len(), 2, "{found:?}");
    let cited = e
        .resolve_citation(found.hits[0].citation.clone())
        .await
        .unwrap();
    assert!(cited.passage.is_some());
    let unit = e.read_unit("m1".into(), 1).await.unwrap();
    assert_eq!(unit.unit.citation.chunk_id, "m1");
    assert!(e.find_people("lantern".into()).await.unwrap().is_empty());

    // The host's channel opens without any host prompt in the corpus.
    e.host_channel().await.unwrap();
    assert!(e.open_direct(id("nobody")).await.is_err());
}

#[tokio::test]
async fn a_corpus_missing_a_required_part_is_refused_naming_it() {
    let home = temp_home();
    home.create().unwrap();
    drop(world::World::open(home.save_path("default")).unwrap());
    let b = Builder::minimal();
    b.conn().execute_batch("DROP TABLE chunks_fts").unwrap();
    let file = b.finish();
    let e = Engine::open(home, Some(file.path().to_path_buf()), Ports::default()).unwrap();
    assert_eq!(
        e.app_status().await.unwrap().corpus,
        CorpusState::Incomplete {
            part: "chunks_fts".into()
        }
    );
}

#[test]
fn hidden_service_lines_do_not_consume_the_search_limit() {
    let r = rig();
    let e = &r.engine;
    let ch = e
        .active_save()
        .unwrap()
        .open_direct_impl(&id("amy"))
        .unwrap();
    let channel = convert::world_channel(&ch).unwrap();
    world::atomic(&e.w(), |conn| {
        world::message::append(
            conn,
            channel,
            &world::Actor::User,
            "tea visible",
            None,
            None,
            1,
        )?;
        let service = serde_json::json!({ "service": true });
        for at in 2..=110 {
            world::message::append(
                conn,
                channel,
                &world::Actor::User,
                "tea hidden",
                None,
                Some(&service),
                at,
            )?;
        }
        Ok(())
    })
    .unwrap();
    let hits = e.search_messages_impl("TEA").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "tea visible");
}

#[test]
fn a_roster_read_never_opens_a_private_plans_channel() {
    let r = rig();
    let e = &r.engine;
    let person = world::PersonId("amy".into());
    let plan = world::fact::NewFact::plan(
        world::Actor::User,
        world::fact::Audience::Own(person.clone()),
        world::Owner::Both,
        1,
        "tea",
    );
    world::fact::write(&e.w(), &plan, 0).unwrap();
    let roster = e.roster_impl().unwrap();
    let row = roster
        .groups
        .iter()
        .flat_map(|g| &g.rows)
        .find(|r| r.person.id == id("amy"))
        .unwrap();
    assert!(matches!(row.recent, Some(Activity::PlanDue { .. })));
    assert!(
        world::channel::find_direct_with(&e.w(), &person)
            .unwrap()
            .is_none()
    );
    let digest = e.digest_impl().unwrap();
    assert_eq!(digest.items.len(), 1);
    assert!(
        world::channel::find_direct_with(&e.w(), &person)
            .unwrap()
            .is_some()
    );
}

/// Compare page costs on populated saves with the same profile and fixture.
/// Run with `cargo test -p application --lib populated_page_timings -- --ignored --nocapture`.
#[test]
#[ignore = "repeatable page timings, no wall-clock assertions"]
fn populated_page_timings() {
    const PEOPLE: usize = 240;
    let mut b = Builder::new();
    b.conn().execute_batch("BEGIN").unwrap();
    for n in 0..PEOPLE {
        let name = format!("person{n}");
        b.person(&name, None);
        persona(&b, &name, &["system"]);
    }
    b.conn().execute_batch("COMMIT").unwrap();
    let r = rig_over(b.finish(), Arc::new(Offline), "");
    let e = &r.engine;
    world::atomic(&e.w(), |conn| {
        for n in 0..PEOPLE {
            let person = world::PersonId(format!("person{n}"));
            let ch = world::channel::direct(conn, &person)?;
            conn.execute(
                "WITH RECURSIVE lines(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM lines WHERE i < 60)
                 INSERT INTO message(channel, author, text, at, attachment)
                 SELECT ?1, CASE WHEN i%2 = 0 THEN ?2 ELSE 'user' END,
                        'About the lantern ' || i, i, json_object('cites', json_array()) FROM lines",
                (ch, &person),
            )?;
            conn.execute(
                "INSERT INTO fact(author, audience_kind, audience_ref, kind, text, created_at)
                 VALUES ('user', 'participants', ?1, 'fact', 'About the lantern', 1)",
                [ch.0.to_string()],
            )?;
        }
        Ok(())
    }).unwrap();
    fn measure<T>(page: &str, run: impl Fn() -> T) {
        std::hint::black_box(run());
        let mut samples = [std::time::Duration::ZERO; 7];
        for sample in &mut samples {
            let start = std::time::Instant::now();
            std::hint::black_box(run());
            *sample = start.elapsed();
        }
        samples.sort_unstable();
        println!("{page} median {:?}", samples[samples.len() / 2]);
    }
    assert_eq!(e.channels_impl().unwrap().len(), PEOPLE + 1);
    assert_eq!(e.digest_impl().unwrap().items.len(), PEOPLE);
    assert_eq!(
        e.facts_impl(FactFilter::default()).unwrap().items.len(),
        PEOPLE
    );
    measure("channels", || e.channels_impl().unwrap());
    measure("digest", || e.digest_impl().unwrap());
    measure("roster", || e.roster_impl().unwrap());
    measure("facts", || e.facts_impl(FactFilter::default()).unwrap());
    measure("search_miss", || {
        e.search_messages_impl("not-in-the-save").unwrap()
    });
    let home = e.home.root().to_owned();
    drop(r);
    std::fs::remove_dir_all(home).unwrap();
}

fn release_fixture(version: &str, policy: &str) -> TempFolio {
    Builder::new()
        .manifest("pack_version", &format!("\"{version}\""))
        .manifest("requires", r#"["neighbor_expand","chat_versions"]"#)
        .manifest("chat_versions", policy)
        .manifest("build_fingerprint", r#""revision-a""#)
        .finish()
}

#[tokio::test]
async fn incompatible_client_is_rejected_by_picker_and_startup() {
    for policy in [
        r#"{"app":">=99.0.0"}"#,
        r#"{"saves":"<1.0.0"}"#,
        r#"{"app":"broken"}"#,
    ] {
        let file = release_fixture("1.0.0", policy);
        assert!(
            matches!(crate::corpus::choose(file.path().to_str().unwrap()), Err(ApiError::Invalid{field}) if field=="corpus_requirement")
        );
        let r = rig_over(file, Arc::new(Offline), "");
        assert!(matches!(
            r.engine.app_status().await.unwrap().corpus,
            CorpusState::MissingRequirement { .. }
        ));
    }
}

#[tokio::test]
async fn save_dependencies_are_checked_before_switch_and_after_restart() {
    use api::views::VersionChange::*;
    let r = rig_over(
        release_fixture("1.2.0", r#"{"app":">=1.0.0","saves":">=1.0.0, <2.0.0"}"#),
        Arc::new(Offline),
        "",
    );
    let e = &r.engine;
    let own = e.check_save("default".into()).await.unwrap();
    assert_eq!(own.saved, own.running);
    assert_eq!(own.saved.pack_range.as_deref(), Some(">=1.0.0, <2.0.0"));
    assert_eq!(own.saved.pack_fingerprint.as_deref(), Some("revision-a"));
    let path = e.home.save_path("another");
    e.new_save("another".into()).await.unwrap();
    let change = |pack: &str, version: &str, range: Option<&str>| {
        let w = World::open(&path).unwrap();
        world::meta::write_opened(
            &w,
            api::VERSION,
            Some(world::meta::PackStamp {
                name: pack,
                version,
                range,
                fingerprint: Some("revision-b"),
            }),
        )
        .unwrap();
    };
    for (name, release, range, expected) in [
        ("other", "1.2.0", None, OtherPack),
        ("fixture", "1.0.0", Some("=1.0.0"), PackOutOfRange),
        ("fixture", "2.0.0", None, PackOutOfRange),
        ("fixture", "1.0.0", Some("garbage"), PackOutOfRange),
    ] {
        change(name, release, range);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            e.check_save("another".into()).await.unwrap().changes,
            [expected]
        );
        assert!(
            matches!(e.switch_save("another".into()).await, Err(ApiError::Invalid{field}) if field=="save_pack")
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(e.open_save(), "default");
    }
    change("fixture", "1.2.0", None);
    assert_eq!(
        e.check_save("another".into()).await.unwrap().changes,
        [OtherPackBuild]
    );
    change("fixture", "1.1.0", Some(">=1.0.0, <2.0.0"));
    assert_eq!(
        e.check_save("another".into()).await.unwrap().changes,
        [OtherPackVersion]
    );
    e.switch_save("another".into()).await.unwrap();
    assert_eq!(
        e.check_save("another".into()).await.unwrap().saved,
        own.running
    );
    let before = world::meta::peek(&path, None).unwrap();
    let next = release_fixture("2.1.0", r#"{"app":">=1.0.0"}"#);
    let restarted =
        Engine::open(e.home().clone(), Some(next.path().into()), Ports::default()).unwrap();
    assert!(restarted.open_save().is_empty());
    assert_eq!(
        restarted
            .check_save("another".into())
            .await
            .unwrap()
            .changes,
        [PackOutOfRange]
    );
    assert_eq!(world::meta::peek(&path, None).unwrap(), before);
}

#[tokio::test]
async fn failed_selection_rolls_back_an_unclaimed_save_binding() {
    let r = rig();
    let e = &r.engine;
    e.new_save("unclaimed".into()).await.unwrap();
    let path = e.home.save_path("unclaimed");
    let before = world::meta::peek(&path, None).unwrap();
    assert_eq!(before.pack, None);
    std::fs::create_dir(e.home.root().join("current_save")).unwrap();
    assert!(e.switch_save("unclaimed".into()).await.is_err());
    assert_eq!(e.open_save(), "default");
    assert_eq!(world::meta::peek(&path, None).unwrap(), before);
}

#[test]
fn invalid_startup_settings_do_not_claim_an_unbound_save() {
    let home = temp_home();
    home.create().unwrap();
    let path = home.save_path("default");
    drop(World::open(&path).unwrap());
    std::fs::write(home.endpoints(), "[").unwrap();
    let f = fixture();
    assert!(Engine::open(home, Some(f.path().into()), Ports::default()).is_err());
    assert_eq!(world::meta::peek(&path, None).unwrap().pack, None);
}

#[tokio::test]
async fn plugin_permissions_expire_and_storage_has_explicit_boundaries() {
    use plugin_api::{Broker, Invocation, Principal};
    use serde_json::json;
    let r = rig();
    let e = &r.engine;
    let ch = world::channel::direct(&e.w(), &"a".into()).unwrap();
    let id = Some(convert::channel_id(ch));
    let mut call = Invocation {
        principal: Principal {
            plugin: "a".into(),
            revision: 1,
            guests: vec![],
            grants: [
                "query:plugin_state.get",
                "query:corpus.catalog",
                "action:plugin_state.set",
                "query:messages.recent",
                "view:chat.overlay",
            ]
            .map(String::from)
            .to_vec(),
            state_version: None,
        },
        epoch: e.epoch(),
        channel: Some(ch.to_string()),
        event: "channel.opened".into(),
        event_id: "event".into(),
        anchor: None,
    };
    assert!(!e.permits(&call));
    call.principal.grants.push("background:b".into());
    assert!(!e.permits(&call));
    call.principal.grants.push("background:a".into());
    assert!(e.permits(&call));
    call.principal.grants.pop();
    e.plugin_frame(
        id.clone(),
        Some(PluginInput {
            kind: "focus.set".into(),
            id: "1".into(),
        }),
    )
    .await
    .unwrap();
    assert!(e.permits(&call));
    let catalog =
        |call: &Invocation, args: serde_json::Value| e.exchange(call, "corpus.catalog", &args);
    let defaults = json!({"namespace":"catalog"});
    assert_eq!(catalog(&call, defaults.clone()), Err("permission"));
    call.principal.grants.push("extension:catalog".into());
    assert_eq!(
        catalog(&call, json!({"namespace":"catalog","person":false})),
        Err("invalid")
    );
    assert_eq!(
        catalog(&call, json!({"namespace":"other"})),
        Err("permission")
    );
    assert_eq!(
        catalog(&call, defaults).unwrap(),
        json!({"version":1,"defaults":{"style":"plain"},"person":null})
    );
    assert_eq!(
        catalog(&call, json!({"namespace":"catalog","person":"amy"})).unwrap()["person"],
        json!({"style":"bright"})
    );
    call.principal.grants.pop();
    let get = |c: &Invocation, key: &str| e.exchange(c, "plugin_state.get", &json!({"scope":key}));
    let set = |c: &Invocation, key: &str| {
        e.exchange(
            c,
            "plugin_state.set",
            &json!({"scope":key,"expected":null,"data":{"x":1}}),
        )
    };
    assert!(set(&call, "save").is_err() && set(&call, "local").is_err());
    assert!(
        e.exchange(
            &call,
            "view.show",
            &json!({"slot":"chat.overlay","image":"https://invalid"})
        )
        .is_err()
    );
    assert!(
        e.exchange(
            &call,
            "view.show",
            &json!({"slot":"chat.toolbar","text":"no"})
        )
        .is_err()
    );
    assert!(
        e.exchange(&call, "messages.recent", &json!({"channel":"2"}))
            .is_err()
    );
    call.principal.state_version = Some(2);
    call.principal
        .grants
        .push("action:plugin_state.local".into());
    for key in ["session", "save", "local"] {
        set(&call, key).unwrap();
        assert!(get(&call, key).unwrap().is_object());
        assert!(set(&call, key).is_err());
        let mut other = call.clone();
        other.principal.plugin = "b".into();
        assert!(get(&other, key).unwrap().is_null());
    }
    call.principal.state_version = Some(1);
    assert!(get(&call, "save").is_err());
    e.close_plugins();
    assert!(!e.permits(&call) && get(&call, "local").is_err());
    e.plugin_frame(
        id.clone(),
        Some(PluginInput {
            kind: "focus.set".into(),
            id: "2".into(),
        }),
    )
    .await
    .unwrap();
    call.epoch = e.epoch();
    call.principal.state_version = Some(2);
    assert!(get(&call, "session").unwrap().is_null());
    assert_eq!(get(&call, "local").unwrap()["x"], 1);
    assert_eq!(get(&call, "save").unwrap()["data"]["x"], 1);
    e.plugin_frame(
        id,
        Some(PluginInput {
            kind: "state.clear".into(),
            id: "a".into(),
        }),
    )
    .await
    .unwrap();
    assert!(get(&call, "local").unwrap().is_null() && get(&call, "save").unwrap().is_null());
}

#[tokio::test]
async fn plugin_cards_and_jobs_expire_with_channel_anchor_and_manifest() {
    use plugin_api::{Broker, Invocation, Principal};
    use serde_json::json;
    let r = rig();
    let e = &r.engine;
    let folder = e.home.plugins().join("reader");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("plugin.toml");
    let manifest = r#"
name="reader"
protocol=1
command=["unused"]
[permissions]
events=["view.activated"]
views=["chat.message_attachment"]
actions=["conversation.interject"]
"#;
    std::fs::write(&path, manifest).unwrap();
    let listing = e.plugins().await.unwrap().pop().unwrap();
    e.set_plugin_enabled("reader".into(), true, listing.requested.clone())
        .await
        .unwrap();
    let pack = &e.corpus().unwrap().plugin_pack;
    let revision = e.ports.plugins.active_revision("reader", pack).unwrap();
    let ch = world::channel::direct(&e.w(), &"amy".into()).unwrap();
    let id = Some(convert::channel_id(ch));
    let frame = |input| e.plugin_frame(id.clone(), input);
    frame(Some(PluginInput {
        kind: "focus.set".into(),
        id: "1".into(),
    }))
    .await
    .unwrap();
    let send = |text, at| {
        world::message::append(&e.w(), ch, &world::Actor::User, text, None, None, at).unwrap()
    };
    let anchor = send("A", 1);
    let mut call = Invocation {
        principal: Principal {
            plugin: "reader".into(),
            revision,
            guests: vec![],
            grants: listing.requested,
            state_version: None,
        },
        epoch: e.epoch(),
        channel: Some(ch.to_string()),
        event: "message.committed".into(),
        event_id: "evt".into(),
        anchor: Some(plugin_api::Anchor {
            id: anchor.to_string(),
            fingerprint: world::scene::fingerprint(&world::message::get(&e.w(), anchor).unwrap()),
        }),
    };
    let show = |call: &Invocation| {
        e.exchange(
            call,
            "view.show",
            &json!({"slot":"chat.message_attachment","text":"note","action":"Inspect"}),
        )
    };
    show(&call).unwrap();
    let original = frame(None).await.unwrap().pop().unwrap();
    world::message::remove(&e.w(), anchor).unwrap();
    assert_eq!(send("B", 2), anchor);
    let activate = Some(PluginInput {
        kind: "view.activated".into(),
        id: original.id,
    });
    assert!(frame(activate).await.is_err());
    assert!(frame(None).await.unwrap().is_empty());
    assert!(show(&call).is_err());
    call.anchor.as_mut().unwrap().fingerprint =
        world::scene::fingerprint(&world::message::get(&e.w(), anchor).unwrap());
    show(&call).unwrap();
    assert_eq!(frame(None).await.unwrap().len(), 1);
    std::fs::write(
        &path,
        manifest.replace("actions=[\"conversation.interject\"]", "actions=[]"),
    )
    .unwrap();
    e.plugins().await.unwrap();
    assert!(!e.ports.plugins.authorized("reader", revision, pack));
    assert!(frame(None).await.unwrap().is_empty());
    {
        let _switch = e.selection.try_write().unwrap();
        e.plugin_frame_impl(
            id.clone(),
            Some(PluginInput {
                kind: "focus.clear".into(),
                id: "3".into(),
            }),
        )
        .unwrap();
    }
    assert!(!e.permits(&call));
    e.close_plugins();
    // Hidden at serial 3. Neither an older focus command nor an in-flight poll
    // may reopen the foreground channel.
    frame(Some(PluginInput {
        kind: "focus.set".into(),
        id: "2".into(),
    }))
    .await
    .unwrap();
    assert!(frame(None).await.is_err());
    assert!(!e.permits(&call));
    call.epoch = e.epoch();
    assert!(!e.permits(&call));
    let group =
        world::channel::create_group(&e.w(), &["amy".into()], None, world::Origin::User).unwrap();
    call.anchor = None;
    call.channel = Some(group.to_string());
    call.principal.grants.push("background:*".into());
    assert!(e.permits(&call));
    world::channel::set_mode(&e.w(), group, world::Mode::Disabled).unwrap();
    assert!(!e.permits(&call));
}

#[tokio::test]
async fn failed_settings_save_keeps_the_entire_previous_snapshot_and_does_not_rename() {
    let r = rig();
    let e = &r.engine;
    let before = e.settings().await.unwrap();
    e.w()
        .execute_batch(
            "CREATE TEMP TRIGGER block_last BEFORE INSERT ON settings
        WHEN NEW.key = 'user.introduced' BEGIN SELECT RAISE(ABORT,'full'); END;",
        )
        .unwrap();
    let mut after = before.clone();
    after.user_name = Some("Ada".into());
    after.bio = Some("Hello".into());
    after.birthday = Some(MonthDay { month: 2, day: 29 });
    after.notifications = !after.notifications;
    after.quiet_hours = None;
    assert!(e.update_settings(after).await.is_err());
    assert_eq!(e.settings().await.unwrap(), before);
    assert!(!r.spy.calls.lock().unwrap().iter().any(|c| c == "rename"));
}

#[tokio::test]
async fn failed_offer_rolls_back_and_other_clients_preserve_sibling_offers() {
    let r = rig();
    let e = &r.engine;
    let direct = e.open_direct(id("amy")).await.unwrap();
    let offer = |purpose: &str| ToolAction::CreateGroup {
        members: vec![person_ref("amy"), person_ref("kal")],
        channel: None,
        purpose: Some(purpose.into()),
    };
    let mid = offer_message(e, &direct, &[offer("a"), offer("b")]);
    let other = reopen(&r, None);
    e.w()
        .execute_batch(
            "CREATE TEMP TRIGGER block_link BEFORE UPDATE OF tool_calls ON message
        BEGIN SELECT RAISE(ABORT,'full'); END;",
        )
        .unwrap();
    let groups = || {
        world::channel::list(&e.w())
            .unwrap()
            .into_iter()
            .filter(|c| c.kind == world::ChannelKind::Group)
            .count()
    };
    let before = groups();
    assert!(e.open_offer(mid.clone(), 0).await.is_err());
    assert_eq!(groups(), before);
    e.w().execute_batch("DROP TRIGGER block_link").unwrap();
    let a = other.open_offer(mid.clone(), 0).await.unwrap();
    let b = e.open_offer(mid.clone(), 1).await.unwrap();
    assert_ne!(a, b);
    assert_eq!(groups(), before + 2);
    let raw = world::message::get(&e.w(), convert::world_message(&mid).unwrap())
        .unwrap()
        .tool_calls
        .unwrap();
    assert_eq!(raw[0]["channel"], serde_json::json!(a));
    assert_eq!(raw[1]["channel"], serde_json::json!(b));
    assert_eq!(other.open_offer(mid.clone(), 1).await.unwrap(), b);
    assert_eq!(e.open_offer(mid, 0).await.unwrap(), a);
    assert_eq!(groups(), before + 2);
}
