//! Saves: which world this process has open, and the operations on the set of them.
//!
//! The file work is in [`crate::saves`]. What lives here is the rule about the open save:
//! a switch (or renaming the open save) closes the world, so it waits for the agent to be
//! idle, and the open save cannot be deleted. The name of the save to open at the next
//! start is one small file in the home directory, which each process reads once; a switch
//! in one process does not move another that is already running.
//!
//! Passwords of encrypted saves are kept here, in memory, by save name, from the moment
//! they are entered. Turning encryption on or off, or changing the password, rewrites the
//! file, so it needs the engine idle and the save closed by this process; another process
//! with the same save open would be left on the old file and must be restarted.

use std::path::Path;
use std::sync::atomic::Ordering;

use tokio::sync::{RwLockReadGuard, RwLockWriteGuard};
use world::World;

use super::{Engine, io};
use crate::lock::SaveLock;
use crate::saves;
use crate::saves::LockedSave;
use api::error::{ApiError, ApiResult};
use api::port::AgentPause;
use api::views::{SaveCheck, SaveInfo, VersionChange, VersionStamp};
use projection::compatibility::{pack_conflict, running};
use projection::convert::world_err;

/// Startup reads (settings, roster, quota) work before a save is chosen. Even
/// a new handler that misses the command guard cannot persist to this connection.
pub(super) fn stand_in() -> ApiResult<World> {
    let world = World::in_memory().map_err(world_err)?;
    world.pragma_update(None, "query_only", true).map_err(io)?;
    Ok(world)
}

/// A foreground command stays with one selection through callbacks and awaits.
/// No database or selection metadata mutex is held by this capability.
pub(super) struct ActiveSave<'a> {
    engine: &'a Engine,
    _lease: RwLockReadGuard<'a, ()>,
}

impl std::ops::Deref for ActiveSave<'_> {
    type Target = Engine;

    fn deref(&self) -> &Engine {
        self.engine
    }
}

/// The versions running now for a given corpus.
pub(crate) fn running_stamp(corpus: Option<&crate::corpus::Corpus>) -> VersionStamp {
    running(corpus.map(|c| &c.manifest))
}

fn incompatible() -> ApiError {
    ApiError::Invalid {
        field: "save_pack".into(),
    }
}

/// Recheck the binding under the write lock. A second client can have bound
/// an unclaimed save since the read-only picker inspection.
pub(crate) fn stamp_opened(w: &World, corpus: Option<&crate::corpus::Corpus>) -> ApiResult<()> {
    stamp_and_select(w, corpus, || Ok(()))
}

fn stamp_and_select(
    w: &World,
    corpus: Option<&crate::corpus::Corpus>,
    select: impl FnOnce() -> std::io::Result<()>,
) -> ApiResult<()> {
    let current = running_stamp(corpus);
    let allowed = world::atomic(w, |conn| {
        let saved = saves::stamp_view(world::meta::read(conn)?);
        let Ok(pack) = projection::compatibility::binding(&saved, &current) else {
            return Ok(false);
        };
        world::meta::write_opened(conn, api::VERSION, pack)?;
        // A failed selection must not leave an unopened save permanently bound.
        select()?;
        Ok(true)
    })
    .map_err(world_err)?;
    if !allowed {
        return Err(incompatible());
    }
    Ok(())
}

impl Engine {
    pub(super) fn active_save(&self) -> ApiResult<ActiveSave<'_>> {
        let lease = self.selection.try_read().map_err(|_| ApiError::Busy)?;
        let open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_empty() {
            return Err(ApiError::NotFound);
        }
        if self.locked.load(Ordering::Relaxed) || self.elsewhere.load(Ordering::Relaxed) {
            return Err(ApiError::Locked);
        }
        Ok(ActiveSave {
            engine: self,
            _lease: lease,
        })
    }

    /// A callback can request a switch from inside a command. Never wait for
    /// that same command to finish. Pause the agent before touching either world.
    pub(super) fn pause_save(&self) -> ApiResult<(AgentPause, RwLockWriteGuard<'_, ()>)> {
        let lease = self.selection.try_write().map_err(|_| ApiError::Busy)?;
        Ok((self.ports.agent.pause()?, lease))
    }

    pub(crate) fn open_save(&self) -> String {
        self.save.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The password entered for save `name` in this process, if any.
    pub(crate) fn password_of(&self, name: &str) -> Option<String> {
        self.passwords
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    /// The password entered for the open save in this process, so a front end that
    /// reopens the engine on the same home can carry it over (in memory only).
    pub fn open_password(&self) -> Option<super::ReopenPassword> {
        let save = self.open_save();
        self.password_of(&save).map(|value| super::ReopenPassword {
            path: self.home.save_path(&save),
            value,
        })
    }

    fn remember(&self, name: &str, password: Option<&str>) {
        let mut all = self.passwords.lock().unwrap_or_else(|e| e.into_inner());
        match password {
            Some(p) => all.insert(name.to_owned(), p.to_owned()),
            None => all.remove(name),
        };
    }

    fn exclusive(&self, name: &str) -> ApiResult<LockedSave<'_>> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let result = LockedSave::upgrade(&self.home, name, &mut held);
        if result.is_err() && held.as_ref().is_none_or(SaveLock::moved) {
            let lock = held.take();
            drop(held);
            self.invalidate_open_save();
            drop(lock);
        }
        result
    }

    fn settle(&self, exclusive: LockedSave<'_>) -> ApiResult<()> {
        let shared = exclusive
            .downgrade()
            .inspect_err(|_| self.invalidate_open_save())?;
        if shared.moved() {
            self.invalidate_open_save();
            return Err(ApiError::OpenElsewhere);
        }
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(shared);
        Ok(())
    }

    /// The versions running now: this app, and the open corpus's pack when there is one.
    pub(crate) fn running_stamp(&self) -> VersionStamp {
        running_stamp(self.corpus.as_deref())
    }

    pub(crate) fn check_save_impl(&self, name: &str) -> ApiResult<SaveCheck> {
        let path = saves::path_of(&self.home, name)?;
        let key = self
            .password_of(name)
            .filter(|_| world::cipher::is_encrypted(&path));
        let saved = saves::stamp_view(world::meta::peek(&path, key.as_deref()).map_err(world_err)?);
        let running = self.running_stamp();
        let changes = saves::changes(&saved, &running);
        Ok(SaveCheck {
            name: name.to_owned(),
            command: changes
                .contains(&VersionChange::NeedsMigration)
                .then(|| saves::migrate_command(&path)),
            changes,
            saved,
            running,
        })
    }

    pub(crate) fn saves_impl(&self) -> Vec<SaveInfo> {
        saves::list(&self.home, &self.open_save(), self.now(), |name| {
            self.password_of(name)
        })
    }

    pub(crate) fn switch_save_impl(&self, name: &str) -> ApiResult<()> {
        let path = saves::path_of(&self.home, name)?;
        let mut open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        // The open save, found changed by another process, is opened again by its name.
        let reopening = open.as_str() == name && self.elsewhere.load(Ordering::Relaxed);
        if open.as_str() == name && !reopening {
            return Ok(());
        }
        let _pause = self.pause_save()?;
        // Held before the file is read, and kept only if the save opens (or is the one
        // already open): the lock of the save being left stays until then.
        let lock = {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if reopening {
                held.take();
            }
            SaveLock::shared(&path)?
        };
        // Opened before anything changes: a file that will not open (another format
        // included), or that wants a password not yet entered (`Locked`), leaves the
        // current world as it was.
        let key = self
            .password_of(name)
            .filter(|_| world::cipher::is_encrypted(&path));
        if let Ok(stamp) = world::meta::peek(&path, key.as_deref())
            && stamp.fit() == world::meta::Fit::Current
            && pack_conflict(&saves::stamp_view(stamp), &self.running_stamp()).is_some()
        {
            return Err(incompatible());
        }
        let next = match World::open_existing(&path, key.as_deref()) {
            Ok(w) => w,
            Err(world::Error::Locked) if reopening => {
                // Encrypted now, under a password not known here: ask for it.
                self.remember(name, None);
                self.locked.store(true, Ordering::Relaxed);
                self.elsewhere.store(false, Ordering::Relaxed);
                *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock);
                return Ok(());
            }
            Err(e) => {
                if reopening {
                    *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock);
                }
                return Err(saves::open_err(&path, e));
            }
        };
        let mut previous = None;
        let result = stamp_and_select(&next, self.corpus.as_deref(), || {
            // Another client may have selected a different save for the next launch.
            let before = self.home.start_save();
            self.home.set_current_save(name)?;
            previous = Some(before);
            Ok(())
        });
        if let Err(error) = result {
            // Compensate for a SQLite commit failure following the pointer rename.
            if let Some(before) = previous
                && self.home.current_save().as_deref() == Some(name)
            {
                let original = match before {
                    super::Start::Open(name) => name,
                    super::Start::Pick { missing } => missing.unwrap_or_default(),
                };
                self.home.set_current_save(&original).map_err(io)?;
            }
            return Err(error);
        }
        *self.missing_save.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.w() = next;
        self.reset_watch();
        self.locked.store(false, Ordering::Relaxed);
        self.elsewhere.store(false, Ordering::Relaxed);
        self.ports.agent.switch_world(&path, key.as_deref());
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock);
        *open = name.to_owned();
        Ok(())
    }

    /// Close the open save and leave none: the world becomes the empty stand-in, the name
    /// for the next start is cleared (so every client starts at the picker), and an
    /// encrypted save's password is forgotten with it.
    pub(crate) fn log_out_impl(&self) -> ApiResult<()> {
        let mut open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_empty() {
            return Ok(());
        }
        let _pause = self.pause_save()?;
        let empty = stand_in()?;
        self.home.clear_current_save().map_err(io)?;
        self.elsewhere.store(false, Ordering::Relaxed);
        *self.w() = empty;
        self.reset_watch();
        self.locked.store(false, Ordering::Relaxed);
        self.ports.agent.switch_world(Path::new(""), None);
        // Both connections are now closed, so another process can safely rewrite.
        self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.remember(&open, None);
        open.clear();
        Ok(())
    }

    pub(crate) fn unlock_impl(&self, name: &str, password: String) -> ApiResult<()> {
        let path = saves::path_of(&self.home, name)?;
        let mut open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if !world::cipher::is_encrypted(&path) {
            return Ok(());
        }
        // The password is tried by reading the record, which writes nothing: opening would
        // write to a save the user has not yet agreed to load.
        let saved = world::meta::peek(&path, Some(&password)).map_err(|e| match e {
            world::Error::Locked => ApiError::WrongPassword,
            other => world_err(other),
        })?;
        if open.as_str() != name || !self.locked.load(Ordering::Relaxed) {
            self.remember(name, Some(&password));
            return Ok(());
        }
        let _pause = self.pause_save()?;
        self.remember(name, Some(&password));
        let waits = !saves::changes(&saves::stamp_view(saved), &self.running_stamp()).is_empty();
        if waits {
            // Back to the picker, where choosing the save shows what differs.
            self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
            self.reset_watch();
            self.locked.store(false, Ordering::Relaxed);
            open.clear();
            return Ok(());
        }
        let next =
            World::open_existing(&path, Some(&password)).map_err(|e| saves::open_err(&path, e))?;
        stamp_opened(&next, self.corpus.as_deref())?;
        *self.w() = next;
        self.reset_watch();
        self.locked.store(false, Ordering::Relaxed);
        self.ports.agent.switch_world(&path, Some(&password));
        Ok(())
    }

    /// Encrypt, re-key or decrypt the open save. The engine's own connection is closed for
    /// the rewrite and reopened under the resulting password.
    pub(crate) fn set_password_impl(
        &self,
        old: Option<String>,
        new: Option<String>,
    ) -> ApiResult<()> {
        let invalid = |field: &str| ApiError::Invalid {
            field: field.into(),
        };
        if old.is_none() && new.is_none() {
            return Err(invalid("password"));
        }
        if new.as_deref().is_some_and(|n| !world::cipher::valid_key(n)) {
            return Err(invalid("new"));
        }
        let open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_empty() {
            return Err(ApiError::NotFound);
        }
        if self.locked.load(Ordering::Relaxed) || self.elsewhere.load(Ordering::Relaxed) {
            return Err(ApiError::Locked);
        }
        let _pause = self.pause_save()?;
        // The file is replaced, so no other process may have it open.
        let exclusive = self.exclusive(&open)?;
        let done = self.rewrite_password(&exclusive, &open, old, new);
        self.settle(exclusive)?;
        done
    }

    fn rewrite_password(
        &self,
        exclusive: &LockedSave<'_>,
        open: &str,
        old: Option<String>,
        new: Option<String>,
    ) -> ApiResult<()> {
        let invalid = |field: &str| ApiError::Invalid {
            field: field.into(),
        };
        let path = exclusive.path();
        // Whether `old` is expected is a fact of the file, not the caller's say.
        if world::cipher::is_encrypted(&path) != old.is_some() {
            return Err(invalid("old"));
        }
        let mut world = self.w();
        drop(std::mem::replace(&mut *world, stand_in()?));
        self.reset_watch();
        // The agent's connection goes too: Windows will not replace a file that is open.
        self.ports.agent.switch_world(Path::new(""), None);
        let done = match (old.as_deref(), new.as_deref()) {
            (None, Some(n)) => world::cipher::encrypt(&path, n),
            (Some(o), Some(n)) => world::cipher::rekey(&path, o, n),
            (Some(o), None) => world::cipher::decrypt(&path, o),
            (None, None) => unreachable!("refused above"),
        };
        // After a failure the file is as it was, so it reopens under the password this
        // process knows (which `old` may not be: a wrong `old` is how it failed).
        let key = if done.is_ok() {
            new.clone()
        } else {
            self.password_of(open)
        };
        let reopened = World::open_existing(&path, key.as_deref()).map_err(world_err);
        match reopened {
            Ok(w) => {
                *world = w;
                self.ports.agent.switch_world(&path, key.as_deref());
            }
            Err(e) => {
                // The engine would otherwise keep writing to a blank world nobody sees:
                // it stays locked until the save opens again.
                self.locked.store(true, Ordering::Relaxed);
                if done.is_ok() {
                    self.remember(open, new.as_deref());
                    return Err(e);
                }
            }
        }
        drop(world);
        done.map_err(|e| match e {
            world::Error::Locked => ApiError::WrongPassword,
            other => world_err(other),
        })?;
        self.remember(open, new.as_deref());
        Ok(())
    }

    pub(crate) fn rename_save_impl(&self, from: &str, to: &str) -> ApiResult<()> {
        let mut open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.as_str() != from {
            LockedSave::acquire(&self.home, from)?.rename(to)?;
            self.move_password(from, to);
            return Ok(());
        }
        let _pause = self.pause_save()?;
        let mut exclusive = self.exclusive(from)?;
        let moved = self.rename_open(&mut exclusive, &mut open, from, to);
        self.settle(exclusive)?;
        moved
    }

    fn rename_open(
        &self,
        exclusive: &mut LockedSave<'_>,
        open: &mut String,
        from: &str,
        to: &str,
    ) -> ApiResult<()> {
        // The open connection is dropped first so its journal is settled and the file can
        // move whole.
        let key = self.password_of(from);
        let mut world = self.w();
        drop(std::mem::replace(&mut *world, stand_in()?));
        let locked = self.locked.load(Ordering::Relaxed);
        let reopen = |name: &str| {
            if locked {
                stand_in()
            } else {
                World::open_existing(self.home.save_path(name), key.as_deref()).map_err(world_err)
            }
        };
        self.reset_watch();
        // The agent's connection goes too: Windows will not move a file that is open.
        self.ports.agent.switch_world(Path::new(""), None);
        let moved = exclusive.rename(to);
        // The new name takes hold only once the file reopens under it and the name for
        // the next start is written; any failure before that puts everything back.
        let next = moved.clone().and_then(|()| {
            let w = reopen(to)?;
            self.home.set_current_save(to).map_err(io)?;
            Ok(w)
        });
        let w = match next {
            Ok(w) => w,
            Err(e) => {
                if moved.is_ok()
                    && let Err(rollback) = exclusive.rename(from)
                {
                    // The old path is no longer ours. Leave both writers detached.
                    *open = to.to_owned();
                    self.move_password(from, to);
                    self.elsewhere.store(true, Ordering::Relaxed);
                    return Err(rollback);
                }
                match reopen(from) {
                    Ok(w) => {
                        *world = w;
                        if !locked {
                            self.ports
                                .agent
                                .switch_world(&self.home.save_path(from), key.as_deref());
                        }
                    }
                    // Nothing writable is open: say so rather than let writes vanish.
                    Err(_) => self.locked.store(true, Ordering::Relaxed),
                }
                return Err(e);
            }
        };
        *world = w;
        drop(world);
        self.move_password(from, to);
        if !locked {
            self.ports
                .agent
                .switch_world(&self.home.save_path(to), key.as_deref());
        }
        *open = to.to_owned();
        Ok(())
    }

    fn move_password(&self, from: &str, to: &str) {
        let key = self.password_of(from);
        self.remember(from, None);
        if let Some(k) = key {
            self.remember(to, Some(&k));
        }
    }

    pub(crate) fn delete_save_impl(&self, name: &str) -> ApiResult<()> {
        let open = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if open.as_str() == name {
            return Err(ApiError::Invalid {
                field: "name".into(),
            });
        }
        LockedSave::acquire(&self.home, name)?.delete()?;
        self.remember(name, None);
        Ok(())
    }

    pub(crate) fn export_save_impl(&self, name: &str, path: &str) -> ApiResult<()> {
        saves::export(
            &self.home,
            name,
            Path::new(path),
            self.password_of(name).as_deref(),
        )
    }

    pub(crate) fn import_save_impl(
        &self,
        path: &str,
        name: Option<&str>,
        password: Option<String>,
    ) -> ApiResult<String> {
        let name =
            saves::import(&self.home, Path::new(path), name, password.as_deref()).map_err(|e| {
                match e {
                    ApiError::Locked if password.is_some() => ApiError::WrongPassword,
                    other => other,
                }
            })?;
        self.remember(&name, password.as_deref());
        Ok(name)
    }
}
