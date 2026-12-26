//! Noticing what another process wrote to the world database (the terminal client next to
//! the app). SQLite's `data_version` changes on this connection only when a different
//! connection committed, so one pragma every few seconds says whether to look further.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use world::changes;

use super::Engine;
use api::error::ApiResult;
use api::events::{MessageAdded, WorldChange};
use api::port::Event;
use projection::convert::{self, world_err};

/// How often [`Engine::watch_external`] looks.
pub const POLL: Duration = Duration::from_secs(2);

/// The most messages announced from one look; the rest follow on the next.
const BATCH: u32 = 200;

/// Where the last look stopped.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    /// A name can be reused after a replacement, logout or unlock.
    generation: u64,
    version: Option<i64>,
    cursor: changes::Cursor,
    /// A rewind or another page requires a read even when the version is unchanged.
    dirty: bool,
    delivering: bool,
}

/// Reserve a page while callbacks run, without holding a lock across a callback.
/// Reentrant polls leave the next page to the normal polling loop.
struct Delivery<'a> {
    watch: &'a Mutex<Watch>,
    generation: u64,
}

impl Delivery<'_> {
    fn current(&self) -> bool {
        self.watch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
            == self.generation
    }
}

impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        if watch.generation == self.generation {
            watch.delivering = false;
        }
    }
}

impl Engine {
    /// Called while holding `save`, before the new agent starts announcing ids.
    pub(super) fn reset_watch(&self) {
        let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        *watch = Watch {
            generation: watch.generation.wrapping_add(1),
            ..Watch::default()
        };
        self.ports.seen.reset();
        self.close_plugins();
    }

    /// The first poll on each connection establishes its baseline. A busy agent
    /// postpones reading changes until a partially streamed reply is complete.
    pub fn poll_external(&self) -> ApiResult<usize> {
        if self.check_open_file() {
            return Ok(0);
        }
        let (delivery, messages, facts, mut channels) = {
            let open = self.save.lock().unwrap_or_else(|e| e.into_inner());
            if open.is_empty()
                || self.locked.load(Ordering::Relaxed)
                || self.elsewhere.load(Ordering::Relaxed)
            {
                return Ok(0);
            }
            let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
            if watch.delivering {
                return Ok(0);
            }
            let version = changes::version(&self.w()).map_err(world_err)?;
            let Some(previous) = watch.version else {
                watch.cursor = changes::Cursor::current(&self.w()).map_err(world_err)?;
                watch.version = Some(version);
                self.ports.seen.take_rewound();
                return Ok(0);
            };
            if self.ports.seen.take_rewound() {
                // A local deletion also needs reconciliation when SQLite's
                // connection-local version has not advanced.
                watch.dirty = true;
            }
            if (previous == version && !watch.dirty) || !self.ports.agent.idle() {
                return Ok(0);
            }
            // A failed read must leave the cursor and version available for retry.
            let page = watch.cursor.read(&self.w(), BATCH).map_err(world_err)?;
            if page.next.last_message() < watch.cursor.last_message() {
                self.ports.seen.forget_above(page.next.last_message());
            }
            watch.version = Some(version);
            watch.cursor = page.next;
            watch.dirty = page.more;
            watch.delivering = true;
            (
                Delivery {
                    watch: &self.watch,
                    generation: watch.generation,
                },
                page.messages,
                page.facts,
                page.refresh,
            )
        };

        let offset = self.now().offset_min;
        let mut announced = 0;
        for m in messages {
            if self.ports.seen.announced(&m) {
                continue;
            }
            // A view may resolve a quote, migrate a legacy picture, or load a
            // large image. Project one at a time, on the originating save only.
            let view = {
                let _open = self.save.lock().unwrap_or_else(|e| e.into_inner());
                if !delivery.current() {
                    return Ok(announced);
                }
                convert::message(&self.w(), &m, offset)
            };
            channels.insert(m.channel);
            self.emit(Event::MessageAdded(MessageAdded { message: view }));
            announced += 1;
        }
        let mut changes: Vec<_> = channels
            .into_iter()
            .map(|channel| WorldChange::Channel {
                id: convert::channel_id(channel),
            })
            .collect();
        if !changes.is_empty() {
            changes.push(WorldChange::Digest);
        }
        changes.extend(facts.into_iter().map(|id| WorldChange::Fact {
            id: convert::fact_id(id),
        }));
        if delivery.current() {
            self.changed(changes);
        }
        Ok(announced)
    }

    /// Whether the file the open save was opened from is still what its path names. If
    /// another process replaced, renamed, deleted or encrypted it, the connection here
    /// points at a file nobody will read: it is dropped for an empty stand-in, the agent is
    /// pointed at nothing, and `WorldChange::Save` is announced once. The window or
    /// terminal then offers to reopen (`switch_save` on the same name). Returns whether the
    /// save is in that state.
    pub fn check_open_file(&self) -> bool {
        let open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_empty() {
            return false;
        }
        if self.elsewhere.load(Ordering::Relaxed) {
            return true;
        }
        let path = self.home().save_path(&open);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        // An unlocked save is encrypted exactly when a password is known here; an
        // in-place re-key by a process that ignores the lock keeps the inode.
        let swapped = !self.locked.load(Ordering::Relaxed)
            && world::cipher::is_encrypted(&path) != self.password_of(&open).is_some();
        if held.as_ref().is_some_and(|lock| !lock.moved()) && !swapped {
            return false;
        }
        let lock = held.take();
        drop(held);
        self.invalidate_open_save();
        drop(lock);
        drop(open);
        self.changed(vec![WorldChange::Save]);
        true
    }

    /// Called with the save selection held. A failed lock conversion must
    /// disconnect both writers just like an externally replaced database.
    pub(super) fn invalidate_open_save(&self) {
        self.elsewhere.store(true, Ordering::Relaxed);
        self.ports
            .agent
            .switch_world(std::path::Path::new(""), None);
        if let Ok(stand_in) = super::saves::stand_in() {
            *self.w() = stand_in;
        }
        self.reset_watch();
        self.locked.store(false, Ordering::Relaxed);
    }

    /// Poll for other processes' writes every `POLL` until the engine is dropped (a
    /// replaced corpus or save-less reopen ends the old engine's watcher). The app spawns
    /// this once per engine.
    pub async fn watch_external(engine: std::sync::Weak<Self>) {
        Self::watch_every(engine, POLL).await;
    }

    pub(super) async fn watch_every(engine: std::sync::Weak<Self>, period: Duration) {
        let mut failing = false;
        // Establish the documented first-look baseline immediately. Sleep
        // between polls without retaining a strong reference to the engine.
        loop {
            let Some(engine) = engine.upgrade() else {
                return;
            };
            // The pragma and the queries are blocking calls on a mutex-guarded connection.
            let looked = tokio::task::spawn_blocking(move || engine.poll_external()).await;
            // Say so once when a look fails and again when it works, not every 2 s.
            let failure = match looked {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if failure.is_some() != failing {
                match &failure {
                    Some(e) => {
                        eprintln!("sermo: checking for changes by another process failed: {e}")
                    }
                    None => {
                        eprintln!("sermo: checking for changes by another process works again")
                    }
                }
                failing = failure.is_some();
            }
            tokio::time::sleep(period).await;
        }
    }
}
