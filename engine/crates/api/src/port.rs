//! Everything the engine reaches outside its own files, behind traits the app supplies.
//!
//! * [`AgentPort`]: whatever needs a model call (a user turn and its replies, a forward, a
//!   request, a forced wrap-up, the host's line and the openings on presence, event seeds,
//!   the rollover after a rename). The agent-bridge crate adapts it to the turn loop.
//! * [`LlmPort`]: the endpoint calls that are not a session (`GET /models`, voices,
//!   `/audio/speech`), implemented over the shared LLM client.
//! * [`KeyStore`]: the system keychain. [`NetPort`]: plain fetches from the corpus's
//!   source site (avatars) and whether the chat endpoint can be reached at all.
//! * [`Sink`]: events to the window.
//!
//! Until a port is wired, [`Unwired`] stands in: it calls nothing, and the app stays in
//! library form, truthfully.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::endpoints::{Endpoints, Profile};
use crate::error::{ApiError, ApiResult};
pub use crate::events::Event;
use crate::types::{ChannelId, MessageId, PersonId};
use crate::views::{EndpointTest, ForwardTo, ImagePart, NetworkSetting};

/// What changed about a group, with the new value (`None`: it was cleared).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupChange {
    Renamed(Option<String>),
    Described(Option<String>),
}

/// Held across a save transition. Dropping the guard resumes task admission,
/// including when an operation returns early with an error.
#[must_use = "keep the pause alive until both connections have switched"]
pub struct AgentPause(Option<Box<dyn FnOnce() + Send>>);

impl AgentPause {
    pub fn new(resume: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(resume)))
    }
}

impl Drop for AgentPause {
    fn drop(&mut self) {
        if let Some(resume) = self.0.take() {
            resume();
        }
    }
}

/// The application owns persistence. A background turn must reserve the same
/// snapshot it used to choose a server until it has bound that server's key.
/// The reservation is opaque to the agent and is released before network I/O.
type Reserve = dyn Fn(&Endpoints) -> ApiResult<Box<dyn Send>> + Send + Sync;

#[derive(Clone, Default)]
pub struct EndpointSelection {
    config: Arc<Endpoints>,
    reserve: Option<Arc<Reserve>>,
}

impl EndpointSelection {
    pub fn shared(
        config: Endpoints,
        reserve: impl Fn(&Endpoints) -> ApiResult<Box<dyn Send>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            config: Arc::new(config),
            reserve: Some(Arc::new(reserve)),
        }
    }

    pub fn config(&self) -> &Endpoints {
        &self.config
    }

    pub fn reserve(&self) -> ApiResult<Option<Box<dyn Send>>> {
        self.reserve
            .as_ref()
            .map(|check| check(&self.config))
            .transpose()
    }
}

/// Standalone agents with in-memory credentials have no external writer.
impl From<Endpoints> for EndpointSelection {
    fn from(config: Endpoints) -> Self {
        Self {
            config: Arc::new(config),
            reserve: None,
        }
    }
}

#[async_trait]
pub trait AgentPort: Send + Sync + 'static {
    /// One quota-metered line, without tools or access to other conversations.
    async fn plugin_line(
        &self,
        _channel: ChannelId,
        _persona: String,
        _prompt: String,
        _valid: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> ApiResult<String> {
        Err(ApiError::NotImplemented)
    }

    /// Whether anything is behind this port. `false` keeps the app in library form.
    fn wired(&self) -> bool {
        true
    }

    /// Store and echo the user's message (`MessageAdded`), return its id at once, and run
    /// the replies in the background (streamed as events).
    async fn send_message(
        &self,
        channel: ChannelId,
        text: String,
        image: Option<ImagePart>,
        reply_to: Option<MessageId>,
    ) -> ApiResult<MessageId>;

    /// Forward a message. To a person or the host it is posted as a forwarded copy in their
    /// direct channel and answered in the background; to the favorites it is kept as its
    /// author wrote it, with no model call. Returns the channel it landed in at once.
    async fn forward(&self, message: MessageId, to: ForwardTo) -> ApiResult<ChannelId>;

    /// Take back the user's message `message` and everything after it in `channel`;
    /// returns its text. Validate before cancelling that channel's replies,
    /// recheck the target at commit and emit `Rewound` only on success.
    async fn rewind(&self, channel: ChannelId, message: MessageId) -> ApiResult<String>;

    /// Delete one message of the channel. Refused while a turn is running there. Emits
    /// `MessageRemoved`.
    async fn delete_message(&self, channel: ChannelId, message: MessageId) -> ApiResult<()>;

    /// Write the channel's latest reply again, in the background. Refusals come back at
    /// once; the new reply arrives as events.
    async fn regenerate(&self, channel: ChannelId, message: MessageId) -> ApiResult<()>;

    /// End the channel's conversation now and write what is worth remembering from it.
    /// Runs in the background; the facts it writes arrive as `WorldChanged`.
    async fn wrapup(&self, channel: ChannelId) -> ApiResult<()>;

    /// The user is present (`opened`: the app was just opened). The digest is already on
    /// screen; this starts what presence asks of the model in the background: wrap-ups of
    /// conversations that ended while away, the host's one line, at most one opening.
    async fn presence(&self, opened: bool) -> ApiResult<()>;

    /// Something happened that may seed an opening outside presence (a commitment fell
    /// due). Runs in the background.
    async fn on_event(&self) -> ApiResult<()>;

    /// The user's name changed: every session rolls over so no log keeps the old one.
    async fn on_rename(&self) -> ApiResult<()>;

    /// Away mode is being turned off: settle the time away and say, in one fixed line in
    /// the host's channel, what fell due meanwhile. Emits `AwayChanged`.
    async fn end_away(&self) -> ApiResult<()> {
        Ok(())
    }

    /// A group was made from a suggestion, or by the host, for `purpose`: write the
    /// group's first line saying why it exists and who suggested it (`by`, or the host
    /// when none). Fixed wording, no model call.
    async fn group_opened(
        &self,
        _channel: ChannelId,
        _by: Option<PersonId>,
        _purpose: String,
    ) -> ApiResult<()> {
        Ok(())
    }

    /// The user took a person found for `topic` from a suggestion by `by` (or the host
    /// when none): put the reason in the person's log and show it as a service line.
    /// Once per reason; no model call.
    async fn found_opened(
        &self,
        _channel: ChannelId,
        _by: Option<PersonId>,
        _topic: String,
    ) -> ApiResult<()> {
        Ok(())
    }

    /// People joined a group or left it (the roster already changed): say so in the group,
    /// for the user and for the members' log. Fixed wording, no model call.
    async fn members_changed(
        &self,
        _channel: ChannelId,
        _joined: Vec<PersonId>,
        _left: Vec<PersonId>,
    ) -> ApiResult<()> {
        Ok(())
    }

    /// A group's name or description changed (the world already holds the new value): say
    /// so in the group, for the user and for the members' log. Fixed wording, no model
    /// call. Call it after every such edit, from whichever command makes it.
    async fn group_changed(&self, _channel: ChannelId, _what: GroupChange) -> ApiResult<()> {
        Ok(())
    }

    /// The endpoints changed; the next call uses these.
    fn set_endpoints(&self, endpoints: EndpointSelection) -> ApiResult<()>;

    /// Whether no model-driven work (a reply, a request, a wrap-up) is running.
    fn idle(&self) -> bool;

    /// Atomically reject a busy agent or reserve it against new commands, ticks
    /// and background jobs until the returned guard is dropped.
    fn pause(&self) -> ApiResult<AgentPause>;

    /// Work on the world database at `path` from now on (a different save, or the same one
    /// after its password changed). Call under a pause, except at startup or when
    /// invalidating a file replaced externally.
    fn switch_world(&self, path: &std::path::Path, key: Option<&str>);
}

/// Display data for one completed call. The opaque cursor advances in
/// completion order, even when the system clock moves backwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallUsage {
    pub cursor: i64,
    pub finished_ms: i64,
    /// Display label including interjections and any historical call types.
    pub shape: String,
    pub model: String,
    pub uncached: i64,
    pub cached: i64,
    pub output: i64,
}

/// Synthesised speech, ready to cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Speech {
    pub bytes: Vec<u8>,
    /// File extension for the format the endpoint returned (`mp3`, `wav`, ...).
    pub ext: String,
}

#[async_trait]
pub trait LlmPort: Send + Sync + 'static {
    /// `GET {base_url}/models`. A failure carries the endpoint's own text.
    async fn models(&self, profile: &Profile) -> ApiResult<Vec<String>>;
    /// Discover models before saving a profile, using only the supplied key.
    async fn models_for_setup(&self, _profile: &Profile, _key: &str) -> ApiResult<Vec<String>> {
        Err(ApiError::NotImplemented)
    }
    /// The voices the read-aloud endpoint offers; empty when it lists none.
    async fn voices(&self, profile: &Profile, model: &str) -> ApiResult<Vec<String>>;
    /// One short message to `model` on `profile`: what came back or why not, and how long
    /// it took. Sent once, without retries, outside any turn.
    async fn probe(&self, profile: &Profile, model: &str) -> ApiResult<EndpointTest>;
    /// `POST {base_url}/audio/speech` for one message's speech.
    async fn speech(
        &self,
        profile: &Profile,
        model: &str,
        voice: Option<&str>,
        text: &str,
    ) -> ApiResult<Speech>;
}

/// Profile keys. Implementations never hand a key back through this trait.
pub trait KeyStore: Send + Sync + 'static {
    /// Called under the home reservation before credential lookup. A store
    /// caching secrets across calls must honor writes from other clients.
    fn observe_revision(&self, _revision: u64) {}

    fn set(&self, profile: &str, key: &str) -> ApiResult<()>;
    /// A locked keychain must not be confused with an unoccupied account.
    fn exists(&self, profile: &str) -> ApiResult<bool>;
    /// Best effort for display only.
    fn has(&self, profile: &str) -> bool {
        self.exists(profile).unwrap_or(false)
    }
    fn delete(&self, profile: &str) -> ApiResult<()>;
    /// Move a key to a renamed profile (no-op when there is none).
    fn rename(&self, from: &str, to: &str) -> ApiResult<()>;
}

#[async_trait]
pub trait NetPort: Send + Sync + 'static {
    /// GET a URL. `Ok(None)`: the server answered without the file; `Err`: no answer
    /// (offline, timed out), worth trying again later.
    async fn get(&self, url: &str) -> Result<Option<Vec<u8>>, String>;
    /// Whether a connection to the endpoint's host can be opened. Sends nothing.
    async fn reachable(&self, base_url: &str) -> bool;
    /// Make later requests (model calls included, when they share this transport) leave
    /// the machine the way `setting` says. The proxy password, if any, is in the keychain
    /// under [`PROXY_ACCOUNT`]. The `Err` says why the setting cannot be used.
    fn set_network(&self, _setting: &NetworkSetting) -> Result<(), String> {
        Ok(())
    }
}

/// The keychain account of the manual proxy's password (a profile name cannot be this:
/// profile names are plain words).
pub const PROXY_ACCOUNT: &str = "(proxy)";

pub trait Sink: Send + Sync + 'static {
    fn emit(&self, event: Event);
}

/// Drops everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSink;

impl Sink for NoSink {
    fn emit(&self, _: Event) {}
}

/// Keeps every event, for tests.
#[derive(Debug, Default)]
pub struct Recorder(pub Mutex<Vec<Event>>);

impl Recorder {
    pub fn take(&self) -> Vec<Event> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Sink for Recorder {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

/// No agent and no LLM client behind the port: the library form.
#[derive(Debug, Default, Clone, Copy)]
pub struct Unwired;

#[async_trait]
impl AgentPort for Unwired {
    fn idle(&self) -> bool {
        true
    }

    fn switch_world(&self, _: &std::path::Path, _: Option<&str>) {}

    fn wired(&self) -> bool {
        false
    }

    async fn send_message(
        &self,
        _: ChannelId,
        _: String,
        _: Option<ImagePart>,
        _: Option<MessageId>,
    ) -> ApiResult<MessageId> {
        Err(ApiError::NotImplemented)
    }

    async fn forward(&self, _: MessageId, _: ForwardTo) -> ApiResult<ChannelId> {
        Err(ApiError::NotImplemented)
    }

    async fn rewind(&self, _: ChannelId, _: MessageId) -> ApiResult<String> {
        Err(ApiError::NotImplemented)
    }

    async fn delete_message(&self, _: ChannelId, _: MessageId) -> ApiResult<()> {
        Err(ApiError::NotImplemented)
    }

    async fn regenerate(&self, _: ChannelId, _: MessageId) -> ApiResult<()> {
        Err(ApiError::NotImplemented)
    }

    async fn wrapup(&self, _: ChannelId) -> ApiResult<()> {
        Err(ApiError::NotImplemented)
    }

    async fn presence(&self, _: bool) -> ApiResult<()> {
        Ok(())
    }

    async fn on_event(&self) -> ApiResult<()> {
        Ok(())
    }

    async fn on_rename(&self) -> ApiResult<()> {
        Ok(())
    }

    fn set_endpoints(&self, _: EndpointSelection) -> ApiResult<()> {
        Ok(())
    }

    fn pause(&self) -> ApiResult<AgentPause> {
        Ok(AgentPause::new(|| {}))
    }
}

#[async_trait]
impl LlmPort for Unwired {
    async fn models(&self, _: &Profile) -> ApiResult<Vec<String>> {
        Err(ApiError::NotImplemented)
    }

    async fn voices(&self, _: &Profile, _: &str) -> ApiResult<Vec<String>> {
        Err(ApiError::NotImplemented)
    }

    async fn probe(&self, _: &Profile, _: &str) -> ApiResult<EndpointTest> {
        Err(ApiError::NotImplemented)
    }

    async fn speech(&self, _: &Profile, _: &str, _: Option<&str>, _: &str) -> ApiResult<Speech> {
        Err(ApiError::NotImplemented)
    }
}

/// Keys in memory: tests, and hosts without a keychain.
#[derive(Default)]
pub struct MemoryKeys(Mutex<BTreeMap<String, String>>);

impl MemoryKeys {
    fn map(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl KeyStore for MemoryKeys {
    fn set(&self, profile: &str, key: &str) -> ApiResult<()> {
        self.map().insert(profile.to_owned(), key.to_owned());
        Ok(())
    }

    fn exists(&self, profile: &str) -> ApiResult<bool> {
        Ok(self.map().contains_key(profile))
    }

    fn delete(&self, profile: &str) -> ApiResult<()> {
        self.map().remove(profile);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> ApiResult<()> {
        if !crate::endpoints::valid_profile_name(from) || !crate::endpoints::valid_profile_name(to)
        {
            return Err(crate::ApiError::Invalid {
                field: "name".into(),
            });
        }
        let mut map = self.map();
        if let Some(k) = map.remove(from) {
            map.insert(to.to_owned(), k);
        }
        Ok(())
    }
}

/// No network: every fetch fails, nothing is reachable.
#[derive(Debug, Default, Clone, Copy)]
pub struct Offline;

#[async_trait]
impl NetPort for Offline {
    async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
        Err("offline".into())
    }

    async fn reachable(&self, _: &str) -> bool {
        false
    }
}
