//! Adapt the application port to a lazy agent and supervise its background turns.
//! Storage, search and model inputs are supplied by the composition root.

mod port;
mod tasks;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use agent::{Agent, Parts};
use api::endpoints::Endpoints;
use api::types::ChannelId;
use api::{ApiError, ApiResult};
use projection::convert::world_err;
use tasks::Tasks;

pub use agent::{Config, Frontend, diag, params::Params as AgentParams};
pub use port::Port;
pub use world::quota::Call;

/// Immutable inputs. The selected save and credentials are kept separately and
/// replaced together so a switch cannot reuse the previous file's password.
pub struct BridgeParts {
    pub corpus: PathBuf,
    pub retrieve: index::params::Retrieve,
    pub config: Config,
    pub llm: llm::Llm,
    pub sink: Arc<dyn api::port::Sink>,
    pub clock: Arc<dyn agent::Clock>,
    pub keys: Arc<dyn model::Keys>,
    pub quiet: bool,
    pub plugins: Option<Arc<dyn plugin_api::Hooks>>,
}

#[derive(Default)]
struct State {
    path: PathBuf,
    password: Option<String>,
    generation: u64,
    endpoints: Endpoints,
    agent: Option<Arc<Agent>>,
}

impl State {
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
        agent.set_endpoints(self.endpoints.clone());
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
        let index = index::Index::open(&self.corpus, self.retrieve.clone()).map_err(io)?;
        let agent = Agent::new(Parts {
            world,
            index,
            config: self.config.clone(),
            endpoints: Endpoints::default(),
            keys: self.keys.clone(),
            llm: self.llm.clone(),
            sink: self.sink.clone(),
            clock: self.clock.clone(),
        })?;
        Ok(match &self.plugins {
            Some(host) => agent.with_plugins(host.clone()),
            None => agent,
        })
    }
}

pub struct AgentBridge {
    parts: Arc<BridgeParts>,
    state: Mutex<State>,
    building: tokio::sync::Mutex<()>,
    tasks: Tasks,
    failures: Mutex<Vec<String>>,
}

fn io(e: impl std::fmt::Display) -> ApiError {
    ApiError::Io {
        detail: e.to_string(),
    }
}

impl AgentBridge {
    pub fn new(parts: BridgeParts) -> Arc<Self> {
        Arc::new(Self {
            parts: Arc::new(parts),
            state: Mutex::default(),
            building: tokio::sync::Mutex::new(()),
            tasks: Tasks::default(),
            failures: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Open the database and index off the executor. Never publish an obsolete
    /// instance if a save switch races the blocking work.
    pub async fn agent(&self) -> ApiResult<Arc<Agent>> {
        if let Some(a) = self.state().agent.clone() {
            return Ok(a);
        }
        let _building = self.building.lock().await;
        let (generation, path, key) = {
            let state = self.state();
            if let Some(a) = &state.agent {
                return Ok(a.clone());
            }
            (state.generation, state.path.clone(), state.password.clone())
        };
        if path.as_os_str().is_empty() {
            return Err(ApiError::NotFound);
        }
        let parts = self.parts.clone();
        let agent = tokio::task::spawn_blocking(move || parts.build(path, key))
            .await
            .map_err(io)??;
        self.state().publish(generation, agent)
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
            eprintln!("dramatis: {what}: {e}");
        }
    }

    /// The failures of background work since the last call (only with `quiet`): the
    /// endpoint's own text for a turn that ended without a reply.
    pub fn take_failures(&self) -> Vec<String> {
        std::mem::take(&mut *self.failures.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Run `f` in the background on the agent; failures go to stderr, since whatever the
    /// user needs to see already arrived as events.
    fn spawn<F, Fut>(self: &Arc<Self>, what: &'static str, f: F)
    where
        F: FnOnce(Arc<Agent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = agent::Result<()>> + Send + 'static,
    {
        self.spawn_in(None, what, f);
    }

    /// [`AgentBridge::spawn`] for work in one channel, which [`AgentBridge::cancel_channel`]
    /// can abandon without touching the rest.
    fn spawn_in<F, Fut>(self: &Arc<Self>, channel: Option<&ChannelId>, what: &'static str, f: F)
    where
        F: FnOnce(Arc<Agent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = agent::Result<()>> + Send + 'static,
    {
        let me = self.clone();
        let generation = self.state().generation;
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
    }

    /// Wait for the selected replies to release their channel before rewinding.
    pub async fn cancel_channel(&self, channel: &ChannelId) -> bool {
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
    use api::port::AgentPort;

    struct Clock;
    impl agent::Clock for Clock {
        fn now(&self) -> world::clock::Now {
            world::clock::Now::new(0, 0)
        }
    }

    #[tokio::test]
    async fn switching_invalidates_builds_and_never_recreates_a_missing_save() {
        let file = folio::fixture::Builder::new().finish();
        let parts = BridgeParts {
            corpus: file.path().to_owned(),
            retrieve: Default::default(),
            config: Config::default(),
            llm: llm::Llm::new(Arc::new(llm::MemoryTransport::new([])), llm::Retry::none()),
            sink: Arc::new(agent::NoSink),
            clock: Arc::new(Clock),
            keys: Arc::new(model::StaticKeys::default()),
            quiet: true,
            plugins: None,
        };
        let bridge = AgentBridge::new(parts);
        let port = Port(bridge.clone());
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
        let (a, b) = tokio::join!(bridge.agent(), bridge.agent());
        let a = a.unwrap();
        assert!(Arc::ptr_eq(&a, &b.unwrap()));
        assert!(!port.idle());
        drop(a);
        assert!(port.idle());
        port.switch_world(&save, None);
        std::fs::remove_file(&save).unwrap();
        assert!(matches!(bridge.agent().await, Err(ApiError::NotFound)));
        assert!(!save.exists());
    }
}
