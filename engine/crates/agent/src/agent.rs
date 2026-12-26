//! The engine's model-facing half: one [`Agent`] per opened world and corpus.
//!
//! Every flow appends to a channel's current log segment, calls the chat endpoint on the
//! whole segment, dispatches the tool calls and appends their results. Nothing sent is
//! ever rewritten; a segment ends only by rolling over into a new one.
//!
//! Locks: the world and the corpus are each behind a mutex that is only held between
//! awaits, always taken in that order (world, then corpus). Flows are ordered per
//! channel: a flow that writes a channel's log or messages holds that channel's async
//! lock (`Agent::lock_channel`) for the whole turn, so a log is never appended to by
//! two flows at once while different channels (and the host) run side by side.
//!
//! Lock order, outermost first: `planner`, then one channel lock, then the std mutexes
//! (world, corpus, caches), none of which is held across an await. No flow holds two
//! channel locks: a flow that touches several channels takes them one at a time, so
//! there is no order among channels to get wrong. `planner` only keeps the flows that
//! choose who speaks unprompted (presence, event seeds) from planning the same seed twice;
//! it is never taken while a channel lock is held.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use api::endpoints::Endpoints;
use api::events::{WorldChange, WorldChanged};
use api::port::EndpointSelection;
use api::tools::{Descriptions, ToolSpec};
use index::Index;
use prompt::guard::Rules;
use prompt::leak::Leaks;
use world::clock::Now;
use world::{ChannelId, SegmentId, World};

use crate::assemble;
use crate::channel_locks::ChannelLocks;
use crate::endpoint::ChatRole;
use crate::error::{Error, Result};
use crate::params;
use crate::persona::Personas;
use crate::session::LogKind;
use crate::text::{Names, Wording};

pub use api::port::{Event, NoSink, Sink};
pub use prompt::Frontend;
pub use world::clock::Clock;

/// The parameter groups the agent reads, and where failed turns leave a line.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub frontend: Frontend,
    pub world: world::params::Params,
    pub find_people: index::params::FindPeople,
    pub agent: params::Params,
    /// `$SERMO_HOME/logs`, where failed turns leave a line; empty: no log.
    pub logs: PathBuf,
}

/// What [`Agent::new`] is built from.
pub struct Parts {
    pub world: World,
    pub index: Index,
    pub personas: Arc<Personas>,
    pub config: Config,
    pub endpoints: Endpoints,
    pub models: model::Client,
    pub sink: Arc<dyn Sink>,
    pub clock: Arc<dyn Clock>,
}

/// Corpus-level values read once at open.
pub(crate) struct Corpus {
    pub wording: Wording,
    pub placeholder: String,
    pub scene: (String, String),
    pub personas: Arc<Personas>,
    pub host_name: String,
    pub year_offset: i32,
    /// The pack's holiday table by local date (`YYYY-MM-DD`); empty when it has none.
    pub holidays: std::collections::BTreeMap<String, Vec<folio::Holiday>>,
    /// The corpus is written in CJK text: a reply with none is not the person's.
    pub cjk: bool,
    /// Built-in descriptions and reply checks depend only on the opened corpus.
    /// Plugin tools stay dynamic and are selected at each turn.
    pub shared_tools: Vec<ToolSpec>,
    pub host_tools: Vec<ToolSpec>,
    pub rules: Rules,
    pub leaks: Leaks,
}

/// A message the host asked to post in a group it is a member of. It goes out once the
/// host's turn is over and its channel lock released.
#[derive(Debug, Clone)]
pub(crate) struct HostPost {
    pub group: ChannelId,
    /// The group's line the post answers.
    pub reply_to: Option<world::MessageId>,
    pub text: String,
    /// The host gets a turn in its own channel with the members' answers.
    pub report_back: bool,
    /// The user's own message led here (else a reminder did, which the quiet hours and
    /// the quota hold back like any unprompted speech).
    pub prompted: bool,
}

pub struct Agent {
    pub(crate) world: Arc<Mutex<World>>,
    pub(crate) index: Mutex<Index>,
    pub(crate) corpus: Corpus,
    pub(crate) config: Config,
    endpoints: Mutex<EndpointSelection>,
    pub(crate) models: model::Client,
    pub(crate) sink: Arc<dyn Sink>,
    pub(crate) clock: Arc<dyn Clock>,
    locks: ChannelLocks,
    /// Serialises the flows that plan unprompted speech; see the module docs.
    pub(crate) planner: tokio::sync::Mutex<()>,
    /// Held while the quota status is read and sent, so a stale status never overtakes
    /// a fresher one at the UI.
    pub(crate) quota_events: Mutex<()>,
    /// Last measured context per channel. Ignore measurements for a previous
    /// segment and estimate from bytes until the first call on the new one.
    pub(crate) filled: Mutex<HashMap<ChannelId, (SegmentId, u64)>>,
    /// Models (`profile/model`) whose endpoint refused a picture. Their history is sent
    /// with the pictures described instead, until one is accepted again. Lost on restart.
    pub(crate) sightless: Mutex<HashSet<String>>,
    /// When the daily seeds were last planned outside a return of the user (`tick`).
    /// Lost on restart, which only makes the next planning earlier.
    pub(crate) daily_planned: Mutex<Option<i64>>,
    /// Posts the host asked for during a turn, sent when the turn is over.
    pub(crate) posts: Mutex<Vec<HostPost>>,
    /// The plugin host, when the front end wires one ([`Agent::with_plugins`]).
    pub(crate) plugins: Option<crate::plugins::Plugins>,
}

impl Agent {
    pub fn new(parts: Parts) -> Result<Self> {
        parts
            .endpoints
            .validate()
            .map_err(|e| Error::Invalid(e.to_string()))?;
        // The library and chat hold separate connections. Both can use the
        // same immutable retrieval cache, including after a save switch.
        parts.index.warm_in_background();
        let folio = parts.index.folio();
        let manifest = folio.manifest();
        use projection::compatibility::{check_chat, pack_conflict, running, stamp_view};
        check_chat(manifest)?;
        let saved = stamp_view(world::meta::read(&parts.world)?);
        if pack_conflict(&saved, &running(Some(manifest))).is_some() {
            return Err(crate::error::Error::Invalid("save_pack".into()));
        }
        let wording = Wording::new(&manifest.wording);
        let descriptions: Descriptions = manifest
            .wording
            .iter()
            .filter(|(k, _)| k.starts_with("tool."))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let corpus = Corpus {
            host_name: wording.get("host.name").to_owned(),
            placeholder: manifest.user_placeholder.clone(),
            scene: manifest.scene_marker.clone(),
            personas: parts.personas,
            year_offset: manifest.year_offset as i32,
            holidays: manifest
                .holidays
                .iter()
                .fold(Default::default(), |mut m, h| {
                    m.entry(h.date.clone())
                        .or_insert_with(Vec::new)
                        .push(h.clone());
                    m
                }),
            cjk: manifest.segmenter_name() == "jieba"
                || manifest
                    .wording
                    .values()
                    .any(|v| v.chars().any(assemble::is_cjk)),
            shared_tools: api::tools::shared_tools(&descriptions),
            host_tools: api::tools::host_tools(&descriptions),
            rules: Rules::new(&wording),
            leaks: Leaks::new(&wording, &manifest.user_placeholder),
            wording,
        };
        // A reused World may still hold another agent's in-memory requests.
        // Fresh inputs always start from the canonical conversation.
        world::log::clear(&parts.world)?;
        Ok(Self {
            world: Arc::new(Mutex::new(parts.world)),
            index: Mutex::new(parts.index),
            corpus,
            config: parts.config,
            endpoints: Mutex::new(parts.endpoints.into()),
            models: parts.models,
            sink: parts.sink,
            clock: parts.clock,
            locks: ChannelLocks::default(),
            planner: tokio::sync::Mutex::new(()),
            quota_events: Mutex::new(()),
            filled: Mutex::new(HashMap::new()),
            sightless: Mutex::new(HashSet::new()),
            daily_planned: Mutex::new(None),
            posts: Mutex::new(Vec::new()),
            plugins: None,
        })
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn ix(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait for a channel's turn. Waiters are served in the order they asked, which is
    /// what keeps two messages to one channel answered in order.
    pub(crate) async fn lock_channel(&self, ch: ChannelId) -> tokio::sync::OwnedMutexGuard<()> {
        self.locks.get(ch).lock_owned().await
    }

    /// The channel's turn if nobody holds it.
    pub(crate) fn try_lock_channel(
        &self,
        ch: ChannelId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.locks.get(ch).try_lock_owned().ok()
    }

    /// Channels with a flow in progress right now.
    pub(crate) fn busy_channels(&self) -> Vec<ChannelId> {
        self.locks.busy()
    }

    pub(crate) fn now(&self) -> Now {
        self.clock.now()
    }

    pub(crate) fn emit(&self, e: Event) {
        self.emit_scoped(e, None);
    }

    pub(crate) fn emit_scoped(&self, e: Event, turn: Option<crate::plugins::TurnTag>) {
        if let Some(plugins) = &self.plugins {
            plugins.observe(&e, turn);
        }
        self.sink.emit(e);
    }

    pub(crate) fn changed(&self, changes: Vec<WorldChange>) {
        if !changes.is_empty() {
            self.emit(Event::WorldChanged(WorldChanged { changes }));
        }
    }

    /// Integration fixtures only. Production callers never borrow a writable database.
    #[cfg(feature = "test-support")]
    pub fn with_world<T>(&self, f: impl FnOnce(&World) -> T) -> T {
        f(&self.db())
    }

    /// Diagnostic usage, strictly after the last displayed cursor.
    pub fn calls_after(&self, cursor: i64) -> Result<Vec<api::port::CallUsage>> {
        let rows = world::quota::calls_after(&self.db(), cursor)?;
        Ok(rows
            .into_iter()
            .map(|call| api::port::CallUsage {
                cursor: call.id,
                finished_ms: call.at,
                shape: call.shape,
                model: call.model,
                uncached: call.uncached,
                cached: call.cached,
                output: call.output,
            })
            .collect())
    }

    /// A channel's messages as the UI renders them, oldest first.
    pub fn history(
        &self,
        channel: world::ChannelId,
        before: Option<world::MessageId>,
        limit: u32,
    ) -> Result<Vec<api::views::Message>> {
        let offset = self.now().offset_min;
        let conn = self.db();
        let msgs = world::message::history(&conn, channel, before, limit)?;
        Ok(msgs
            .iter()
            .map(|m| crate::view::message(&conn, m, offset))
            .collect())
    }

    /// Whether a person may have a session: he has a persona in the corpus.
    pub fn has_persona(&self, person: &str) -> bool {
        self.corpus.personas.has_persona(person)
    }

    pub fn personas(&self) -> &Personas {
        &self.corpus.personas
    }

    /// How the user is named in corpus text right now (for display as well).
    pub fn names(&self) -> Result<Names> {
        self.names_now(&self.db())
    }

    /// The endpoints the next call uses; switching takes effect at the next call.
    pub fn set_endpoints(&self, endpoints: impl Into<EndpointSelection>) -> Result<()> {
        let selection = endpoints.into();
        selection
            .config()
            .validate()
            .map_err(|e| Error::Invalid(e.to_string()))?;
        *self.endpoints.lock().unwrap_or_else(|e| e.into_inner()) = selection;
        Ok(())
    }

    pub fn endpoints(&self) -> Endpoints {
        self.endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config()
            .clone()
    }

    pub(crate) fn chat(&self) -> Result<(ChatRole, model::Target)> {
        self.role_for(LogKind::Person)
    }

    /// Cover chat, host, plugins and autonomous turns with one binding path.
    /// The application checks the selected revision and excludes writers while
    /// we resolve its credentials. Never hold the agent mutex during disk I/O.
    pub(crate) fn role_for(&self, kind: LogKind) -> Result<(ChatRole, model::Target)> {
        let selection = self
            .endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let role = match kind {
            LogKind::Person => ChatRole::resolve(selection.config())?,
            LogKind::Host => ChatRole::resolve_host(selection.config())?,
        };
        let _guard = selection.reserve().map_err(|_| Error::EndpointChanged)?;
        let target = self.models.bind(&role.profile, &role.model.id)?;
        Ok((role, target))
    }

    /// Display name of a person, the id when the roster lacks him.
    pub(crate) fn display(&self, person: &str) -> Result<String> {
        Ok(self
            .ix()
            .folio()
            .person(person)?
            .map(|p| p.display)
            .unwrap_or_else(|| person.to_owned()))
    }
}
