//! Adapt the application port to a lazy agent and supervise its background turns.
//! Storage, search and model inputs are supplied by the composition root.

mod port;
mod tasks;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use agent::{Agent, Parts, persona::Personas};

use api::endpoints::Endpoints;
use api::types::ChannelId;
use api::{ApiError, ApiResult};
use projection::convert::world_err;
use tasks::Tasks;

pub use agent::{Config, Frontend, diag, params::Params as AgentParams};
use port::Port;
pub use world::quota::Call;

type CorpusSource = dyn Fn() -> ApiResult<(index::Index, Arc<Personas>)> + Send + Sync;

/// Immutable inputs. The selected save and credentials are kept separately and
/// replaced together so a switch cannot reuse the previous file's password.
pub struct BridgeParts {
    /// Supplied by the selected corpus. A path alone cannot identify its build.
    pub open_corpus: Arc<CorpusSource>,
    pub config: Config,
    pub models: model::Client,
    pub sink: Arc<dyn api::port::Sink>,
    pub clock: Arc<dyn agent::Clock>,
    pub quiet: bool,
    pub plugins: Option<Arc<dyn plugin_api::Hooks>>,
}

#[derive(Default)]
struct State {
    path: PathBuf,
    password: Option<String>,
    generation: u64,
    paused: bool,
    endpoints: api::port::EndpointSelection,
    agent: Option<Arc<Agent>>,
}

impl State {
    fn idle(&self) -> bool {
        // An awaited command or a scheduled tick may still own a reference.
        !self.paused
            && self
                .agent
                .as_ref()
                .is_none_or(|a| Arc::strong_count(a) == 1)
    }

    fn select(&mut self, path: &std::path::Path, key: Option<&str>) {
        self.generation = self.generation.wrapping_add(1);
        self.path = path.to_owned();
        self.password = key.map(str::to_owned);
        self.agent = None;
    }

    fn publish(&mut self, generation: u64, agent: Agent) -> ApiResult<Arc<Agent>> {
        if self.generation != generation {
            return Err(ApiError::Busy);
        }
        // The profile may have changed while the index was loading.
        agent.set_endpoints(self.endpoints.clone())?;
        let agent = Arc::new(agent);
        self.agent = Some(agent.clone());
        Ok(agent)
    }
}

impl BridgeParts {
    fn build(&self, path: PathBuf, key: Option<String>) -> ApiResult<Agent> {
        if !path.is_file() {
            return Err(ApiError::NotFound);
        }
        let world = world::World::open_existing(path, key.as_deref()).map_err(world_err)?;
        let (index, personas) = (self.open_corpus)()?;
        let agent = Agent::new(Parts {
            world,
            index,
            personas,
            config: self.config.clone(),
            endpoints: Endpoints::default(),
            models: self.models.clone(),
            sink: self.sink.clone(),
            clock: self.clock.clone(),
        })?;
        Ok(match &self.plugins {
            Some(host) => agent.with_plugins(host.clone()),
            None => agent,
        })
    }
}

/// Host controls for a connected agent. Commands use the application port.
///
/// ```compile_fail,E0624
/// async fn bypass(controls: &agent_bridge::AgentBridge) {
///     let agent = controls.agent().await;
/// }
/// ```
pub struct AgentBridge {
    parts: Arc<BridgeParts>,
    state: Mutex<State>,
    building: Arc<tokio::sync::Mutex<()>>,
    tasks: Tasks,
    failures: Mutex<Vec<String>>,
}

fn io(e: impl std::fmt::Display) -> ApiError {
    ApiError::Io {
        detail: e.to_string(),
    }
}

impl AgentBridge {
    /// Hand the host only task controls. The application receives the separate
    /// command port that can select a save and set endpoints.
    pub fn connect(parts: BridgeParts) -> (Arc<Self>, Arc<dyn api::port::AgentPort>) {
        let controls = Arc::new(Self {
            parts: Arc::new(parts),
            state: Mutex::default(),
            building: Arc::default(),
            tasks: Tasks::default(),
            failures: Mutex::default(),
        });
        let port = Arc::new(Port(controls.clone()));
        (controls, port)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Open the database and index off the executor. Never publish an obsolete
    /// instance if a save switch races the blocking work.
    async fn agent(&self) -> ApiResult<Arc<Agent>> {
        let generation = {
            let state = self.state();
            if state.paused {
                return Err(ApiError::Busy);
            }
            if let Some(a) = &state.agent {
                return Ok(a.clone());
            }
            state.generation
        };
        let building = self.building.clone().lock_owned().await;
        let (path, key) = {
            let state = self.state();
            if state.paused || generation != state.generation {
                return Err(ApiError::Busy);
            }
            if let Some(a) = &state.agent {
                return Ok(a.clone());
            }
            (state.path.clone(), state.password.clone())
        };
        if path.as_os_str().is_empty() {
            return Err(ApiError::NotFound);
        }
        let parts = self.parts.clone();
        // Cancelling an async waiter cannot cancel a running blocking task.
        // Keep the reservation with the actual database open through publication.
        let (agent, _building) =
            tokio::task::spawn_blocking(move || (parts.build(path, key), building))
                .await
                .map_err(io)?;
        self.state().publish(generation, agent?)
    }

    pub async fn calls_after(&self, after: i64) -> ApiResult<Vec<Call>> {
        self.agent()
            .await?
            .with_world(|w| world::quota::calls_after(w, after))
            .map_err(world_err)
    }
    fn failed(&self, what: &str, e: impl std::fmt::Display) {
        if self.parts.quiet {
            let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
            failures.push(format!("{what}: {e}"));
        } else {
            eprintln!("sermo: {what}: {e}");
        }
    }

    /// The failures of background work since the last call (only with `quiet`): the
    /// endpoint's own text for a turn that ended without a reply.
    pub fn take_failures(&self) -> Vec<String> {
        std::mem::take(&mut *self.failures.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Run `f` in the background on the agent; failures go to stderr, since whatever the
    /// user needs to see already arrived as events.
    fn spawn<F, Fut>(self: &Arc<Self>, what: &'static str, f: F) -> ApiResult<()>
    where
        F: FnOnce(Arc<Agent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = agent::Result<()>> + Send + 'static,
    {
        self.spawn_in(None, what, f)
    }

    /// [`AgentBridge::spawn`] for work in one channel, which [`AgentBridge::cancel_channel`]
    /// can abandon without touching the rest.
    fn spawn_in<F, Fut>(
        self: &Arc<Self>,
        channel: Option<&ChannelId>,
        what: &'static str,
        f: F,
    ) -> ApiResult<()>
    where
        F: FnOnce(Arc<Agent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = agent::Result<()>> + Send + 'static,
    {
        let me = self.clone();
        // The same lock protects pause admission and task registration.
        let state = self.state();
        if state.paused {
            return Err(ApiError::Busy);
        }
        let generation = state.generation;
        self.tasks.spawn(channel, async move {
            match me.agent().await {
                Ok(a) => {
                    if me.state().generation != generation {
                        return;
                    }
                    if let Err(e) = f(a).await {
                        me.failed(what, e);
                    }
                }
                Err(e) => me.failed(what, e),
            }
        });
        Ok(())
    }

    /// Wait for the selected replies to release their channel before rewinding.
    async fn cancel_channel(&self, channel: &ChannelId) -> bool {
        self.tasks.cancel_channel(channel).await
    }

    pub async fn idle(&self) {
        self.tasks.idle().await;
    }

    pub fn cancel(&self) {
        self.tasks.cancel();
    }

    /// One scheduled step: idle conversations wrap up, due seeds may open. `present`: the
    /// user is about (the window shown, the terminal in use), so the daily seeds may open.
    pub async fn tick(self: &Arc<Self>, present: bool) {
        if let Ok(a) = self.agent().await
            && let Err(e) = a.tick(present).await
        {
            self.failed("tick", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Clock;
    impl agent::Clock for Clock {
        fn now(&self) -> world::clock::Now {
            world::clock::Now::new(0, 0)
        }
    }

    fn parts(file: &std::path::Path) -> BridgeParts {
        BridgeParts {
            open_corpus: {
                let path = file.to_owned();
                Arc::new(move || {
                    let index = index::Index::open(&path, Default::default()).map_err(io)?;
                    let personas = Personas::load(index.folio()).map_err(io)?;
                    Ok((index, Arc::new(personas)))
                })
            },
            config: Config::default(),
            models: model::Client::new(
                llm::Llm::new(Arc::new(llm::MemoryTransport::new([])), llm::Retry::none()),
                Arc::new(model::StaticKeys::default()),
            ),
            sink: Arc::new(agent::NoSink),
            clock: Arc::new(Clock),
            quiet: true,
            plugins: None,
        }
    }

    #[tokio::test]
    async fn only_a_valid_rewind_cancels_a_pending_reply_even_for_noncanonical_ids() {
        use projection::convert::{channel_id, message_id};
        use world::{Actor, channel, message};

        let file = folio::fixture::Builder::new().finish();
        let (bridge, port) = AgentBridge::connect(parts(file.path()));
        let save = file.path().with_extension("rewind-save");
        let writer = world::World::open(&save).unwrap();
        let person = world::PersonId::from("amy");
        let ch = channel::direct(&writer, &person).unwrap();
        let elsewhere = channel::direct(&writer, &"bob".into()).unwrap();
        let send =
            |ch, author| message::append(&writer, ch, &author, "hello", None, None, 1).unwrap();
        let valid = send(ch, Actor::User);
        let wrong_channel = send(elsewhere, Actor::User);
        let wrong_author = send(ch, Actor::Person(person));
        port.switch_world(&save, None);
        bridge
            .tasks
            .spawn(Some(&channel_id(ch)), std::future::pending());
        for invalid in [wrong_channel, wrong_author, world::MessageId(999)] {
            assert!(
                port.rewind(channel_id(ch), message_id(invalid))
                    .await
                    .is_err()
            );
            assert!(!bridge.tasks.empty());
        }
        let alias = ChannelId(format!("0{ch}"));
        assert_eq!(
            port.rewind(alias, message_id(valid)).await.unwrap(),
            "hello"
        );
        assert!(bridge.tasks.empty());
        assert!(message::get(&writer, wrong_channel).is_ok());
    }

    #[tokio::test]
    async fn switching_invalidates_builds_and_never_recreates_a_missing_save() {
        let file = folio::fixture::Builder::new().finish();
        let (bridge, port) = AgentBridge::connect(parts(file.path()));
        let save = file.path().with_extension("bridge-save");
        drop(world::World::open(&save).unwrap());
        port.switch_world(&save, None);
        let generation = bridge.state().generation;
        let building = bridge.parts.build(save.clone(), None).unwrap();
        port.switch_world(&save, None);
        assert!(matches!(
            bridge.state().publish(generation, building),
            Err(ApiError::Busy)
        ));
        assert!(bridge.state().agent.is_none());

        // A second caller queued on a cold open belongs to the old selection.
        // It must never run its command against the newly selected save.
        let opening = bridge.building.lock().await;
        assert!(matches!(port.pause(), Err(ApiError::Busy)));
        let mut queued = std::pin::pin!(bridge.agent());
        tokio::select! {
            biased;
            _ = &mut queued => panic!("a cold open bypassed the reservation"),
            () = std::future::ready(()) => {}
        }
        port.switch_world(&save, None);
        drop(opening);
        assert!(matches!(queued.await, Err(ApiError::Busy)));

        let (a, b) = tokio::join!(bridge.agent(), bridge.agent());
        let a = a.unwrap();
        assert!(Arc::ptr_eq(&a, &b.unwrap()));
        assert!(!port.idle());
        assert!(matches!(port.pause(), Err(ApiError::Busy)));
        drop(a);
        assert!(port.idle());
        let pause = port.pause().unwrap();
        assert!(!port.idle());
        assert!(matches!(port.pause(), Err(ApiError::Busy)));
        assert!(matches!(bridge.agent().await, Err(ApiError::Busy)));
        assert_eq!(port.presence(false).await, Err(ApiError::Busy));
        assert!(bridge.tasks.empty());
        // A reserved credential cannot replace a valid selection, even during a
        // paused editor transaction or through the direct Agent entry point.
        let good = Endpoints::from_toml(
            "profile = [{ name='chat', base_url='http://localhost', wire_api='responses' }]",
        )
        .unwrap();
        port.set_endpoints(good.clone().into()).unwrap();
        let mut bad = good.clone();
        bad.profiles[0].name = api::port::PROXY_ACCOUNT.into();
        assert!(matches!(
            port.set_endpoints(bad.clone().into()),
            Err(ApiError::Invalid { .. })
        ));
        assert_eq!(bridge.state().endpoints.config(), &good);
        drop(pause);
        {
            let agent = bridge.agent().await.unwrap();
            assert!(agent.set_endpoints(bad).is_err());
            assert_eq!(agent.endpoints(), good);
        }
        assert!(port.idle());
        assert!(bridge.agent().await.is_ok());
        port.switch_world(&save, None);
        std::fs::remove_file(&save).unwrap();
        assert!(matches!(bridge.agent().await, Err(ApiError::NotFound)));
        assert!(!save.exists());
    }
}
