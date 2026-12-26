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

use world::World;

use super::{Engine, io};
use crate::lock::{self, SaveLock};
use crate::saves;
use crate::update;
use api::error::{ApiError, ApiResult};
use api::views::{SaveCheck, SaveInfo, VersionChange, VersionStamp};
use projection::convert::world_err;

/// The versions running now for a given corpus.
pub(crate) fn running_stamp(corpus: Option<&crate::corpus::Corpus>) -> VersionStamp {
    VersionStamp {
        app: Some(update::VERSION.to_owned()),
        pack: corpus.map(|c| c.manifest.pack.clone()),
        pack_version: corpus.map(|c| c.manifest.pack_version.trim().to_owned()),
        schema: world::SCHEMA_VERSION as u32,
    }
}

/// A save has opened: its first reads must answer, and then it is recorded as last opened
/// with the running versions. Failing to record (a file that cannot be written) does not
/// stop play; it only leaves the old record, so the next open asks again.
pub(crate) fn stamp_opened(w: &World, corpus: Option<&crate::corpus::Corpus>) -> ApiResult<()> {
    world::meta::probe(w).map_err(world_err)?;
    let pack = corpus.map(|c| (c.manifest.pack.as_str(), c.manifest.pack_version.trim()));
    let _ = world::meta::write(w, update::VERSION, pack);
    Ok(())
}

impl Engine {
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
    pub fn open_password(&self) -> Option<String> {
        self.password_of(&self.open_save())
    }

    fn remember(&self, name: &str, password: Option<&str>) {
        let mut all = self.passwords.lock().unwrap_or_else(|e| e.into_inner());
        match password {
            Some(p) => all.insert(name.to_owned(), p.to_owned()),
            None => all.remove(name),
        };
    }

    /// Be the only process with save `name` open, for a step that rewrites, moves or
    /// deletes its file. `ours`: this process has it open, and lets its own hold go for the
    /// moment (a process conflicts with itself); it is back if the lock is refused.
    fn exclusive(&self, name: &str, ours: bool) -> ApiResult<SaveLock> {
        let path = self.home.save_path(name);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let mine = if ours { held.take() } else { None };
        let opened = mine.as_ref().and_then(SaveLock::opened);
        // Dropped before asking, or this process is the one that refuses.
        drop(mine);
        SaveLock::exclusive(&path).inspect_err(|_| {
            if ours {
                *held = SaveLock::shared(&path).ok().map(|l| l.with_opened(opened));
            }
        })
    }

    /// Lock the open save shared again after a step that held it exclusively.
    fn settle(&self, exclusive: SaveLock) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = exclusive.downgrade().ok();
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
        if !self.ports.agent.idle() {
            return Err(ApiError::Busy);
        }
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
        stamp_opened(&next, self.corpus.as_deref())?;
        self.home.set_current_save(name).map_err(io)?;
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
        if !self.ports.agent.idle() {
            return Err(ApiError::Busy);
        }
        self.home.clear_current_save().map_err(io)?;
        self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.elsewhere.store(false, Ordering::Relaxed);
        // The connection is dropped so the file is settled and free for other processes.
        *self.w() = World::in_memory().map_err(world_err)?;
        self.reset_watch();
        self.locked.store(false, Ordering::Relaxed);
        self.ports.agent.switch_world(Path::new(""), None);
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
        self.remember(name, Some(&password));
        if open.as_str() == name && self.locked.load(Ordering::Relaxed) {
            let waits =
                !saves::changes(&saves::stamp_view(saved), &self.running_stamp()).is_empty();
            if waits {
                // Back to the picker, where choosing the save shows what differs.
                self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
                self.reset_watch();
                self.locked.store(false, Ordering::Relaxed);
                open.clear();
                return Ok(());
            }
            let next = World::open_existing(&path, Some(&password))
                .map_err(|e| saves::open_err(&path, e))?;
            stamp_opened(&next, self.corpus.as_deref())?;
            *self.w() = next;
            self.reset_watch();
            self.locked.store(false, Ordering::Relaxed);
            self.ports.agent.switch_world(&path, Some(&password));
        }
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
        if !self.ports.agent.idle() {
            return Err(ApiError::Busy);
        }
        // The file is replaced, so no other process may have it open.
        let exclusive = self.exclusive(&open, true)?;
        let done = self.rewrite_password(&open, old, new);
        self.settle(exclusive);
        done
    }

    fn rewrite_password(
        &self,
        open: &str,
        old: Option<String>,
        new: Option<String>,
    ) -> ApiResult<()> {
        let invalid = |field: &str| ApiError::Invalid {
            field: field.into(),
        };
        let path = self.home.save_path(open);
        // Whether `old` is expected is a fact of the file, not the caller's say.
        if world::cipher::is_encrypted(&path) != old.is_some() {
            return Err(invalid("old"));
        }
        let mut world = self.w();
        drop(std::mem::replace(
            &mut *world,
            World::in_memory().map_err(world_err)?,
        ));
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
        self.ports.agent.switch_world(&path, key.as_deref());
        let reopened = World::open_existing(&path, key.as_deref()).map_err(world_err);
        match reopened {
            Ok(w) => *world = w,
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
            saves::path_of(&self.home, from)?;
            let exclusive = self.exclusive(from, false)?;
            let moved = saves::rename(&self.home, from, to);
            drop(exclusive);
            if moved.is_ok() {
                lock::forget(&self.home.save_path(from));
                self.move_password(from, to);
            }
            return moved;
        }
        saves::path_of(&self.home, from)?;
        if !self.ports.agent.idle() {
            return Err(ApiError::Busy);
        }
        let exclusive = self.exclusive(from, true)?;
        let moved = self.rename_open(&mut open, from, to);
        if moved.is_ok() {
            drop(exclusive);
            lock::forget(&self.home.save_path(from));
            *self.held.lock().unwrap_or_else(|e| e.into_inner()) =
                SaveLock::shared(&self.home.save_path(to)).ok();
        } else {
            self.settle(exclusive);
        }
        moved
    }

    fn rename_open(&self, open: &mut String, from: &str, to: &str) -> ApiResult<()> {
        // The open connection is dropped first so its journal is settled and the file can
        // move whole.
        let key = self.password_of(from);
        let mut world = self.w();
        drop(std::mem::replace(
            &mut *world,
            World::in_memory().map_err(world_err)?,
        ));
        let locked = self.locked.load(Ordering::Relaxed);
        let reopen = |name: &str| {
            if locked {
                World::in_memory()
            } else {
                World::open_existing(self.home.save_path(name), key.as_deref())
            }
            .map_err(world_err)
        };
        self.reset_watch();
        // The agent's connection goes too: Windows will not move a file that is open.
        self.ports.agent.switch_world(Path::new(""), None);
        let moved = saves::rename(&self.home, from, to);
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
                if moved.is_ok() {
                    let _ = saves::rename(&self.home, to, from);
                }
                self.ports
                    .agent
                    .switch_world(&self.home.save_path(from), key.as_deref());
                match reopen(from) {
                    Ok(w) => *world = w,
                    // Nothing writable is open: say so rather than let writes vanish.
                    Err(_) => self.locked.store(true, Ordering::Relaxed),
                }
                return Err(e);
            }
        };
        *world = w;
        drop(world);
        self.move_password(from, to);
        self.ports
            .agent
            .switch_world(&self.home.save_path(to), key.as_deref());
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
        if self.open_save() == name {
            return Err(ApiError::Invalid {
                field: "name".into(),
            });
        }
        saves::path_of(&self.home, name)?;
        let exclusive = self.exclusive(name, false)?;
        let deleted = saves::delete(&self.home, name);
        drop(exclusive);
        if deleted.is_ok() {
            lock::forget(&self.home.save_path(name));
            self.remember(name, None);
        }
        deleted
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
