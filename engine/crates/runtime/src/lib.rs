//! Compose the application, background turns and system services for both clients.
//! The application owns the selected save. All event sources share one tracked sink.

use std::path::PathBuf;
use std::sync::Arc;

use agent_bridge::{AgentParams, BridgeParts, Config};
use api::{ApiError, ApiResult, port::Sink};
use application::{
    Engine, Ports,
    home::Home,
    params::Params,
    tracking::{Seen, Tracking},
};
use llm::Transport;

pub use agent_bridge::{AgentBridge, Call, Frontend, diag};

/// Everything a front end holds: the engine it issues commands to, and, when a corpus is
/// open, the bridge that runs the model-driven work behind it.
pub struct Runtime {
    pub engine: Arc<Engine>,
    pub bridge: Option<Arc<AgentBridge>>,
}

/// What differs between front ends and tests: the byte transport, where keys come from and
/// where background failures go.
#[derive(Default)]
pub struct Options {
    /// `None`: HTTP.
    pub transport: Option<Arc<dyn Transport>>,
    /// Override the agent credential reader; `None`: the keychain only.
    pub keys: Option<Arc<dyn model::Keys>>,
    /// Collect background failures instead of printing them.
    pub quiet: bool,
    /// Which front end this is; the host explains only that one's operations.
    pub frontend: Frontend,
    /// The password of the current save, when it is encrypted and the front end has it
    /// (e.g. reopening the desktop runtime after a corpus switch).
    pub password: Option<String>,
    /// What to do when the engine asks to be opened again (a corpus was chosen); `None`:
    /// nothing, the front end asks the user to restart.
    pub restart: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The system's file dialog for a corpus, where the front end has one.
    pub choose_file: Option<application::engine::ChooseFile>,
    /// The system's folder dialog, where the front end has one.
    pub choose_folder: Option<application::engine::ChooseFile>,
    /// Opens a web address in the system browser, where the front end can.
    pub open_url: Option<application::engine::OpenUrl>,
}

impl Runtime {
    pub fn open(
        home: Home,
        folio: Option<PathBuf>,
        sink: Arc<dyn Sink>,
        options: Options,
    ) -> ApiResult<Self> {
        let (params, agent_params) = configuration(&home, folio.is_some())?;
        let services = model_service::connect(options.transport, &home.network())?;
        let plugins = Arc::new(plugin::Host::for_client(
            home.plugins(),
            Some(home.logs()),
            api::VERSION,
            matches!(options.frontend, Frontend::Terminal),
        ));
        let seen = Arc::new(Seen::default());
        let sink: Arc<dyn Sink> = Arc::new(Tracking {
            inner: sink,
            seen: seen.clone(),
        });
        let mut ports = Ports {
            llm: services.llm,
            keys: services.keys.clone(),
            net: services.net,
            sink: sink.clone(),
            seen,
            restart: options.restart.unwrap_or_else(|| Arc::new(|| {})),
            choose_file: options.choose_file,
            choose_folder: options.choose_folder,
            open_url: options.open_url,
            plugins: plugins.clone(),
            ..Ports::default()
        };
        home.create().map_err(|e| ApiError::Io {
            detail: e.to_string(),
        })?;
        let selection = application::corpus::Selection::open(
            folio.as_deref(),
            params.retrieve.clone(),
            &home.prompts(),
        );
        let bridge = selection.agent_source().map(|open_corpus| {
            let (controls, port) = AgentBridge::connect(BridgeParts {
                open_corpus: Arc::new(open_corpus),
                config: Config {
                    frontend: options.frontend,
                    world: params.world.clone(),
                    find_people: params.find_people.clone(),
                    agent: agent_params,
                    logs: home.logs(),
                },
                models: match options.keys {
                    Some(keys) => services.client.with_keys(keys),
                    None => services.client,
                },
                sink,
                clock: ports.clock.clone(),
                quiet: options.quiet,
                plugins: Some(plugins.clone()),
            });
            ports.agent = port;
            controls
        });
        let engine = Arc::new(Engine::open_configured(
            home,
            selection,
            ports,
            options.password,
            params,
        )?);
        plugins.attach(Arc::<Engine>::downgrade(&engine));
        engine.start_plugins();
        Ok(Self { engine, bridge })
    }
}

fn configuration(home: &Home, with_agent: bool) -> ApiResult<(Params, AgentParams)> {
    let path = home.params();
    if with_agent {
        Params::load_with(&path)
    } else {
        Params::load(&path).map(|p| (p, AgentParams::default()))
    }
    .map_err(|detail| ApiError::Io { detail })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(tag: &str, params: Option<&str>) -> Home {
        let root = std::env::temp_dir().join(format!("sermo-bridge-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(root);
        home.create().unwrap();
        if let Some(text) = params {
            std::fs::write(home.params(), text).unwrap();
        }
        home
    }

    #[test]
    fn the_agents_parameters_follow_the_file_and_a_bad_one_is_an_error() {
        let absent = home_with("absent", None);
        assert_eq!(configuration(&absent, true).unwrap().1, Default::default());

        // Keys of other crates' groups sit in the same file.
        let mixed = home_with(
            "mixed",
            Some("[roll]\nk = 100.0\n[media]\ncache_gb = 0.5\n[cost]\nw = 3.0\nc = 0.75\n"),
        );
        let (app, agent) = configuration(&mixed, true).unwrap();
        assert_eq!(app.media.cache_gb, 0.5);
        assert_eq!(agent.roll.k, 100.0);
        assert_eq!(agent.cost.w, 3.0);
        assert_eq!(app.world.cost.c, 0.75);

        let bad = home_with("bad", Some("[roll]\nk = \"many\"\n"));
        assert!(matches!(
            configuration(&bad, true),
            Err(ApiError::Io { .. })
        ));
        assert!(configuration(&bad, false).is_ok());
        for h in [absent, mixed, bad] {
            std::fs::remove_dir_all(h.root()).unwrap();
        }
    }
}
