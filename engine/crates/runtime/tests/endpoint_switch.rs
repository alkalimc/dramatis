//! Two clients share one home and credential store. Exercise the real background
//! reply path without opening a socket or consulting the system keychain.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agent_bridge::{AgentBridge, BridgeParts};
use api::endpoints::WireApi;
use api::port::KeyStore;
use api::views::EndpointSetup;
use api::{Api, ApiError, ApiResult};
use application::{
    Engine, Ports,
    corpus::Selection,
    home::{Home, TemporaryHome},
};
use folio::fixture::{Builder, TempFolio};
use llm::{Canned, Llm, MemoryTransport, Retry, Secret};

const ORIGINAL: &str = "https://original.invalid/v1";
const PROFILE: &str = "shared";
const REPLY: &str = r#"data: {"choices":[{"index":0,"delta":{"content":"Hi."},"finish_reason":"stop"}]}

data: [DONE]

"#;

#[derive(Default)]
struct Keys {
    key: Mutex<Option<Secret>>,
    reads: AtomicUsize,
    revision: AtomicU64,
}

impl KeyStore for Keys {
    fn observe_revision(&self, revision: u64) {
        self.revision.store(revision, Ordering::Relaxed);
    }

    fn set(&self, profile: &str, key: &str) -> ApiResult<()> {
        assert_eq!(profile, PROFILE);
        *self.key.lock().unwrap() = Some(Secret::new(key));
        Ok(())
    }

    fn exists(&self, profile: &str) -> ApiResult<bool> {
        assert_eq!(profile, PROFILE);
        Ok(self.key.lock().unwrap().is_some())
    }

    fn rename(&self, _: &str, _: &str) -> ApiResult<()> {
        unreachable!()
    }

    fn delete(&self, _: &str) -> ApiResult<()> {
        unreachable!()
    }
}

impl model::Keys for Keys {
    fn get(&self, profile: &str, origin: &str) -> llm::Result<Option<Secret>> {
        assert_eq!(origin, "https://original.invalid");
        self.reads.fetch_add(1, Ordering::Relaxed);
        assert_eq!(profile, PROFILE);
        Ok(self.key.lock().unwrap().clone())
    }
}

fn setup(url: &str, key: Option<&str>) -> EndpointSetup {
    EndpointSetup {
        name: PROFILE.into(),
        base_url: url.into(),
        wire_api: WireApi::Chat,
        model: "model".into(),
        host_model: None,
        key: key.map(str::to_owned),
    }
}

struct Clients {
    writer: Engine,
    reader: Engine,
    bridge: Arc<AgentBridge>,
    keys: Arc<Keys>,
    transport: Arc<MemoryTransport>,
    _folio: TempFolio,
    _session: Option<TemporaryHome>,
    _home: tempfile::TempDir,
}

impl Clients {
    async fn open() -> Self {
        Self::session(false).await
    }

    async fn session(fresh: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let keys = Arc::new(Keys::default());
        let mut ports = Ports {
            keys: keys.clone(),
            ..Ports::default()
        };
        let writer = Engine::open(home.clone(), None, ports.clone()).unwrap();
        // An unkeyed profile may change servers without changing its name.
        writer.setup_endpoint(setup(ORIGINAL, None)).await.unwrap();
        let temporary = fresh.then(|| TemporaryHome::new(&home).unwrap());
        let home = temporary.as_ref().map_or(home, TemporaryHome::home);
        let folio = Builder::new().finish();
        let selection = Selection::open(Some(folio.path()), Default::default(), &home.prompts());
        let transport = Arc::new(MemoryTransport::new([Ok(Canned::ok(REPLY))]));
        let (bridge, agent) = AgentBridge::connect(BridgeParts {
            open_corpus: Arc::new(selection.agent_source().unwrap()),
            config: Default::default(),
            models: model::Client::new(Llm::new(transport.clone(), Retry::none()), keys.clone()),
            sink: ports.sink.clone(),
            clock: ports.clock.clone(),
            quiet: true,
            plugins: None,
        });
        ports.agent = agent;
        let reader =
            Engine::open_configured(home, selection, ports, None, Default::default()).unwrap();
        reader.new_save("example".into()).await.unwrap();
        reader.switch_save("example".into()).await.unwrap();
        Self {
            writer,
            reader,
            bridge,
            keys,
            transport,
            _folio: folio,
            _session: temporary,
            _home: dir,
        }
    }

    async fn send(&self) -> ApiResult<()> {
        let host = self.reader.host_channel().await.unwrap();
        let sent = self
            .reader
            .send_message(host, "Hello".into(), None, None)
            .await;
        self.bridge.idle().await;
        sent.map(|_| ())
    }
}

#[tokio::test]
async fn a_stale_agent_cannot_read_the_new_servers_key_or_contact_the_old_server() {
    for (fresh, warm) in [(false, false), (false, true), (true, false), (true, true)] {
        let clients = Clients::session(fresh).await;
        if warm {
            // Also cover an agent already holding the original selection.
            clients.bridge.calls_after(0).await.unwrap();
        }
        clients
            .writer
            .setup_endpoint(setup("https://replacement.invalid/v1", Some("synthetic")))
            .await
            .unwrap();
        assert_eq!(
            clients.reader.fetch_models(PROFILE.into()).await,
            Err(ApiError::Busy)
        );
        let sent = clients.send().await;
        assert_eq!(clients.keys.reads.load(Ordering::Relaxed), 0);
        assert!(clients.transport.sent().is_empty());
        // Posting may succeed before the background task tries to bind its key.
        match sent {
            Ok(()) => assert!(!clients.bridge.take_failures().is_empty()),
            Err(error) => assert_eq!(error, ApiError::Busy),
        }
    }
}

#[tokio::test]
async fn an_unchanged_server_can_use_the_new_key_for_a_background_reply() {
    let clients = Clients::open().await;
    clients
        .writer
        .setup_endpoint(setup(ORIGINAL, Some("synthetic")))
        .await
        .unwrap();
    clients.send().await.unwrap();
    assert_eq!(clients.bridge.take_failures(), Vec::<String>::new());
    assert!(clients.keys.reads.load(Ordering::Relaxed) > 0);
    let sent = clients.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, format!("{ORIGINAL}/chat/completions"));
    assert!(sent[0].headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization") && value == "Bearer synthetic"
    }));
}

#[tokio::test]
async fn every_key_rotation_is_visible_without_a_configuration_change() {
    let clients = Clients::open().await;
    let path = clients.reader.home().endpoints();
    let config = std::fs::read(&path).unwrap();
    for key in ["first", "second"] {
        let before = clients.keys.revision.load(Ordering::Relaxed);
        clients
            .writer
            .set_key(PROFILE.into(), key.into())
            .await
            .unwrap();
        clients.keys.revision.store(before, Ordering::Relaxed);
        assert!(clients.reader.endpoints().await.unwrap().profiles[0].has_key);
        assert!(clients.keys.revision.load(Ordering::Relaxed) > before);
        assert_eq!(std::fs::read(&path).unwrap(), config);
    }
}

#[tokio::test]
async fn fresh_clients_can_use_but_cannot_mutate_shared_credentials() {
    let clients = Clients::session(true).await;
    let home = clients.writer.home();
    assert_ne!(home.root(), clients.reader.home().root());
    assert_eq!(home.endpoints(), clients.reader.home().endpoints());
    assert!(
        clients
            .reader
            .set_key(PROFILE.into(), "forbidden".into())
            .await
            .is_err()
    );
    assert!(clients.reader.remove_profile(PROFILE.into()).await.is_err());
    assert!(!clients.keys.exists(PROFILE).unwrap());
    clients
        .writer
        .set_key(PROFILE.into(), "first".into())
        .await
        .unwrap();
    clients.reader.endpoints().await.unwrap();
    let before = clients.keys.revision.load(Ordering::Relaxed);
    clients
        .writer
        .set_key(PROFILE.into(), "new".into())
        .await
        .unwrap();
    clients.keys.revision.store(before, Ordering::Relaxed);
    clients.send().await.unwrap();
    assert!(clients.keys.revision.load(Ordering::Relaxed) > before);
    let sent = clients.transport.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer new")
    );
}
