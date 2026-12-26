//! The engine's side of plugins (`plugin-api` contract, `docs/plugins.md`): the hook points the
//! flows call. Nothing here can fail a turn. A plugin that errors, times out or answers
//! nonsense contributes nothing, and the turn goes on as if it were not installed.
//!
//! Why the `prompt` hook writes into the turn's own entry and nowhere else: a segment's
//! prefix (blocks A, B, C and the tool list) is what the endpoint caches, and it is
//! byte-identical for the segment's life. A plugin's lines change from turn to turn, so
//! they join the harness lines of the entry being appended, after the cached part.
//! Plugin tools are the one thing that reaches the tool list; a change in which are
//! offered rolls the segment over like any other change of that list.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use api::events::Event;
use api::tools::ToolSpec;
use api::types::Author;
use plugin_api::{Audience, Context, Hook, Hooks, MESSAGE_CHARS, Notification, ToolError, clip};
use serde_json::{Value, json};
use world::channel;

use crate::agent::Agent;
use crate::error::Result;
use crate::session::{LogKind, Turn};

/// Reuse Tokio's blocking pool during normal turns. A host using a different executor
/// still gets an isolated thread for the blocking request.
/// `None`: the thread could not be started, or the work panicked.
pub(crate) async fn off<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        return runtime.spawn_blocking(work).await.ok();
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(work());
        })
        .ok()?;
    rx.await.ok()
}

fn audience(kind: LogKind) -> Audience {
    match kind {
        LogKind::Host => Audience::Host,
        LogKind::Person => Audience::Persons,
    }
}

/// Allocated before prompt assembly. A tool call can precede the first message row.
#[derive(Clone, Copy)]
pub(crate) struct TurnTag {
    id: u64,
    pub delta: u64,
}

impl TurnTag {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            delta: 0,
        }
    }
}

pub(crate) struct Plugins {
    host: Arc<dyn Hooks>,
    session: Arc<Session>,
}

/// Immutable data only. Queued work must not retain the agent or lock either database.
struct Session {
    id: u64,
    pack: plugin_api::PackInfo,
    scene: (String, String),
    host: String,
    names: BTreeMap<String, String>,
    extensions: BTreeMap<String, folio::Extension>,
}

// Drop the requesting future to revoke the worker's access. Wait only for
// a short local SQLite operation, never for a reply or a busy database.
struct Lease(Arc<Storage>);
struct Storage {
    world: std::sync::Mutex<Option<Arc<std::sync::Mutex<world::World>>>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0
            .world
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

impl Storage {
    fn access<T>(
        &self,
        f: impl FnOnce(&world::World) -> world::Result<T>,
    ) -> std::result::Result<T, plugin_api::StateUnavailable> {
        use plugin_api::StateUnavailable;
        let lease = self.world.lock().map_err(|_| StateUnavailable)?;
        let db = lease
            .as_ref()
            .ok_or(StateUnavailable)?
            .try_lock()
            .map_err(|_| StateUnavailable)?;
        world::plugin_state::without_wait(&db, || f(&db)).map_err(|_| StateUnavailable)
    }
}

impl plugin_api::State for Storage {
    fn read(&self, plugin: &str) -> std::result::Result<Value, plugin_api::StateUnavailable> {
        self.access(|db| world::plugin_state::read(db, plugin))
    }

    fn replace(
        &self,
        plugin: &str,
        expected: &Value,
        version: u16,
        data: &Value,
    ) -> std::result::Result<(), plugin_api::StateUnavailable> {
        self.access(|db| world::plugin_state::replace(db, plugin, expected, version, data))
    }
}

struct Snapshot {
    anchor: Option<plugin_api::Anchor>,
    storage: Option<Arc<Storage>>,
    session: Arc<Session>,
    turn: Option<TurnTag>,
    author: Option<Author>,
    channel: Value,
}

impl Context for Snapshot {
    fn anchor(&self) -> Option<plugin_api::Anchor> {
        self.anchor.clone()
    }
    fn pack(&self) -> &plugin_api::PackInfo {
        &self.session.pack
    }

    fn state(&self) -> Option<&dyn plugin_api::State> {
        self.storage.as_deref().map(|s| s as &dyn plugin_api::State)
    }

    fn live(&self) -> bool {
        self.storage
            .as_ref()
            .is_none_or(|s| s.world.lock().is_ok_and(|v| v.is_some()))
    }

    fn fields(&self, namespace: Option<&str>) -> Value {
        let session = &self.session;
        let mut speaker = json!(self.author);
        let mut person = None;
        match &self.author {
            Some(Author::Host) => speaker["name"] = json!(session.host),
            Some(Author::Person { id }) => {
                speaker["name"] = json!(session.names.get(&id.0).unwrap_or(&id.0));
                person = Some(&id.0);
            }
            _ => {}
        }
        let extension = namespace.and_then(|key| {
            let ext = session.extensions.get(key)?;
            Some(json!({
                "namespace": key,
                "version": ext.version,
                "defaults": ext.defaults,
                "person": person.and_then(|id| ext.persons.get(id)),
            }))
        });
        json!({
            "session_id": session.id.to_string(),
            "turn_id": self.turn.map(|t| t.id.to_string()),
            "speaker": speaker,
            "channel": self.channel,
            "pack": {"name": session.pack.name, "version": session.pack.version, "scene_marker": session.scene},
            "extension": extension,
        })
    }
}

impl Plugins {
    /// Only client-visible events. Never read raw model streams, attachments or memory.
    pub fn observe(&self, event: &Event, turn: Option<TurnTag>) {
        let (hook, author, channel) = match event {
            Event::MessageAdded(e) => (Hook::Message, Some(&e.message.author), &e.message.channel),
            Event::MessageDelta(e) => (Hook::MessageDelta, Some(&e.author), &e.channel),
            Event::TurnActivity(e) => (Hook::Turn, Some(&e.author), &e.channel),
            Event::MessageRemoved(e) => (Hook::History, None, &e.channel),
            Event::Rewound(e) => (Hook::History, None, &e.channel),
            _ => return,
        };
        if !self.host.interested(hook) {
            return;
        }
        let params = match event {
            Event::MessageAdded(e) => {
                let m = &e.message;
                json!({
                    "id": m.id, "truncated":m.text.chars().nth(MESSAGE_CHARS).is_some(),
                    "text": clip(&m.text, MESSAGE_CHARS), "service": m.service, "at": m.at,
                })
            }
            Event::MessageDelta(e) => json!({
                "id":e.message, "index":turn.map(|t| t.delta),
                "delta":clip(&e.delta, MESSAGE_CHARS), "truncated":e.delta.chars().nth(MESSAGE_CHARS).is_some(),
            }),
            Event::TurnActivity(e) => json!({"state":e.state}),
            Event::MessageRemoved(e) => {
                json!({"kind":"removed", "id":e.message})
            }
            Event::Rewound(e) => json!({"kind":"rewound", "from":e.from}),
            _ => return,
        };
        self.host.notify(Notification {
            hook,
            params,
            context: Arc::new(Snapshot {
                anchor: match event {
                    Event::MessageAdded(e) => Some(plugin_api::Anchor {
                        id: e.message.id.0.clone(),
                        fingerprint: e.message.anchor_fingerprint.clone(),
                    }),
                    _ => None,
                },
                storage: None,
                session: self.session.clone(),
                turn,
                author: author.cloned(),
                channel: json!({"id":channel}),
            }),
        });
    }
}

impl Agent {
    /// A guest spends the normal interjection budget. It never inherits a
    /// conversation log, hidden tools, memories or a cached system prefix.
    pub async fn plugin_line(
        &self,
        ch: world::ChannelId,
        persona: String,
        prompt: String,
    ) -> Result<String> {
        use crate::error::Error;
        let _lease = self.try_lock_channel(ch).ok_or(Error::Busy)?;
        if !self.decide(world::quota::CallKind::Interjection)?.allowed() {
            return Err(Error::Busy);
        }
        let (role, ep) = self.role_for(LogKind::Person)?;
        let req = llm::Request {
            system: vec![llm::SystemBlock {
                text: persona,
                cache_mark: false,
            }],
            messages: vec![llm::Message::user(&prompt)],
            tool_choice: llm::ToolChoice::None,
            max_output: Some(300),
            ..Default::default()
        };
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            self.llm.complete(&ep, &req),
        )
        .await
        .map_err(|_| Error::Busy)??;
        let model = self.shape_for(&role, LogKind::Person, &self.names()?).model;
        crate::meter::record(
            &self.db(),
            self.now().ms,
            world::Shape::Interject,
            Some(ch),
            &model,
            reply.usage,
            role.prices(),
            role.cache_write_ratio(),
            role.per_request(),
            &self.config.world.cost,
            &self.config.agent.cost,
        )?;
        self.emit_quota()?;
        if reply.stop != llm::Stop::EndTurn {
            return Err(Error::Invalid("incomplete reply".into()));
        }
        Ok(reply.text())
    }

    /// Wire the plugin host in; called once, before the agent is shared.
    pub fn with_plugins(mut self, host: Arc<dyn Hooks>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let folio = self
            .index
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .folio();
        let extensions = folio.extensions().unwrap_or_default();
        let session = Session {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            pack: plugin_api::PackInfo {
                name: folio.manifest().pack.clone(),
                version: folio.manifest().pack_version.clone(),
                extensions: extensions
                    .iter()
                    .map(|(k, e)| (k.clone(), e.version.get()))
                    .collect(),
            },
            scene: self.corpus.scene.clone(),
            host: self.corpus.host_name.clone(),
            names: folio
                .persons()
                .unwrap_or_default()
                .into_iter()
                .map(|p| (p.person_id, p.display))
                .collect(),
            extensions,
        };
        self.plugins = Some(Plugins {
            host,
            session: Arc::new(session),
        });
        self
    }

    fn listener(&self, hook: Hook) -> Option<&Plugins> {
        self.plugins.as_ref().filter(|p| p.host.interested(hook))
    }

    /// Hook `tool`: the specs of enabled plugins' tools for a session of this kind, to
    /// follow the built-in list.
    pub(crate) fn plugin_tools(&self, kind: LogKind) -> Vec<ToolSpec> {
        let Some(plugins) = &self.plugins else {
            return Vec::new();
        };
        plugins
            .host
            .tools(audience(kind), &plugins.session.pack)
            .into_iter()
            .map(|t| ToolSpec {
                name: t.name,
                description: t.description,
                parameters: t.parameters,
            })
            .collect()
    }

    /// What a plugin is told about where it is called: the channel and who is in it.
    fn plugin_context(&self, plugins: &Plugins, turn: &Turn) -> (Snapshot, Lease) {
        let ch = turn.channel;
        let conn = self.db();
        let channel = match channel::get(&conn, ch) {
            Ok(c) => {
                let kind = if c.is_host_channel() {
                    "host"
                } else if c.kind == world::ChannelKind::Group {
                    "group"
                } else {
                    "direct"
                };
                let people = c.persons();
                let persons: Vec<&str> = people.iter().map(|p| p.as_str()).collect();
                json!({"id": ch.0.to_string(), "kind": kind, "persons": persons})
            }
            Err(_) => json!({"id": ch.0.to_string()}),
        };
        let storage = Arc::new(Storage {
            world: std::sync::Mutex::new(Some(self.world.clone())),
        });
        (
            Snapshot {
                anchor: None,
                storage: Some(storage.clone()),
                session: plugins.session.clone(),
                channel,
                turn: Some(turn.tag),
                author: Some(crate::view::author(&turn.speaker)),
            },
            Lease(storage),
        )
    }

    /// Hook `prompt`: lines for the entry of a turn the user started.
    pub(crate) async fn plugin_lines(&self, turn: &Turn, user_text: &str) -> Vec<String> {
        let Some(plugins) = self.listener(Hook::Prompt) else {
            return Vec::new();
        };
        let (context, _lease) = self.plugin_context(plugins, turn);
        let text = clip(user_text, MESSAGE_CHARS);
        let host = plugins.host.clone();
        off(move || host.prompt_lines(&text, &context))
            .await
            .unwrap_or_default()
    }

    /// Hook `tool_result`: the result as the model will read it.
    pub(crate) async fn plugin_result(
        &self,
        turn: &Turn,
        name: &str,
        args: &str,
        output: String,
    ) -> String {
        let Some(plugins) = self.listener(Hook::ToolResult) else {
            return output;
        };
        let (context, _lease) = self.plugin_context(plugins, turn);
        let host = plugins.host.clone();
        let (name, args, kept) = (name.to_owned(), args.to_owned(), output.clone());
        off(move || host.tool_result(&name, &args, output, &context))
            .await
            .unwrap_or(kept)
    }

    /// Run a tool a plugin added. The text is what the model reads back, in the corpus's
    /// own words for "not available" and "refused".
    pub(crate) async fn plugin_dispatch(
        &self,
        turn: &Turn,
        kind: LogKind,
        name: &str,
        arguments: &str,
        names: &crate::text::Names,
    ) -> Result<String> {
        let w = &self.corpus.wording;
        let unavailable = || {
            w.fill(
                "harness.error.unavailable",
                names,
                &[("detail", ""), ("id", "")],
            )
        };
        let Some(plugins) = self.plugins.as_ref().filter(|_| !turn.wrapup) else {
            return Ok(unavailable());
        };
        let (context, _lease) = self.plugin_context(plugins, turn);
        let host = plugins.host.clone();
        let (name, arguments) = (name.to_owned(), arguments.to_owned());
        let out = off(move || host.call_tool(audience(kind), &name, &arguments, &context)).await;
        Ok(match out {
            Some(Ok(text)) => text,
            Some(Err(ToolError::Refused(why))) => w.fill(
                "harness.error.refused",
                names,
                &[("detail", &why), ("id", &why)],
            ),
            _ => unavailable(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::off;

    #[test]
    fn alternate_executor_can_run_blocking_hooks() {
        let caller = std::thread::current().id();
        let worker = futures::executor::block_on(off(|| std::thread::current().id()));
        assert_ne!(caller, worker.unwrap());
    }

    #[tokio::test]
    async fn blocking_hooks_leave_the_runtime_worker_free() {
        let caller = std::thread::current().id();
        let worker = off(|| std::thread::current().id()).await;
        assert_ne!(caller, worker.unwrap());
    }
}

#[test]
fn cancelled_request_revokes_detached_worker_storage() {
    use plugin_api::State;
    let world = Arc::new(std::sync::Mutex::new(world::World::in_memory().unwrap()));
    let worker = Arc::new(Storage {
        world: std::sync::Mutex::new(Some(world.clone())),
    });
    let lease = Lease(worker.clone());
    assert!(worker.read("demo").unwrap().is_null());
    let guard = world.lock().unwrap();
    assert!(worker.read("demo").is_err());
    drop(guard);
    drop(lease);
    assert_eq!(Arc::strong_count(&world), 1);
    assert!(worker.replace("demo", &Value::Null, 1, &json!({})).is_err());
}
