//! Profile keys in the system keychain: service `sermo`, account `profile.<name>`.
//! A key is never read from the environment or a file, and never printed.
//!
//! Each read of a legacy keychain item can raise a macOS password prompt, so a key is
//! read at most once per process: the first `get` keeps it in memory, `set` and `delete`
//! keep the copy in step. Asking whether a key exists (`has`) requests only attributes.
//! A locked desktop credential store may still prompt for an unlock.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use llm::{Error, Result, Secret};

pub const SERVICE: &str = "sermo";
const LEGACY: &str = "dramatis";

pub fn account(profile: &str) -> String {
    format!("profile.{profile}")
}

/// Where keys are kept. The system keychain in production, a fake in tests.
trait Store: Send + Sync {
    /// `None` when the profile has no stored key. May prompt.
    fn read(&self, profile: &str) -> Result<Option<Secret>>;
    /// Whether a key is stored, without reading it.
    fn exists(&self, profile: &str) -> Result<bool>;
    fn write(&self, profile: &str, key: &str) -> Result<()>;
    fn remove(&self, profile: &str) -> Result<()>;
}

/// Serialize a profile's store accesses and cache updates. A slow first read must
/// never put a stale key back after another thread deletes or replaces it. A prompt
/// for one profile still allows unrelated profiles to proceed.
type Slot = Arc<Mutex<Option<Secret>>>;

/// A store with the keys it has read held in memory. Absent keys are not remembered:
/// another process (the app, the terminal client) may add one at any time, and looking
/// for a missing item never prompts.
struct Cached<S> {
    store: S,
    keys: Mutex<HashMap<String, Slot>>,
}

impl<S: Store> Cached<S> {
    fn new(store: S) -> Self {
        Self {
            store,
            keys: Mutex::default(),
        }
    }

    fn slot(&self, profile: &str) -> Slot {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = keys.get(profile) {
            return slot.clone();
        }
        keys.entry(profile.to_owned()).or_default().clone()
    }

    fn with_slot<T>(
        &self,
        profile: &str,
        operation: impl FnOnce(&mut Option<Secret>) -> Result<T>,
    ) -> Result<T> {
        let slot = self.slot(profile);
        let mut key = slot.lock().unwrap_or_else(|e| e.into_inner());
        let result = operation(&mut key);
        // Failed lookups, existence probes and deletes otherwise keep a mutex
        // for every name ever seen. Never detach a slot that has a waiter.
        // The registry is held only for lookup/removal, never during storage I/O.
        if key.is_none() {
            let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::strong_count(&slot) == 2 {
                // registry and this operation
                keys.remove(profile);
            }
            drop(key);
            drop(slot);
        }
        result
    }

    fn get(&self, profile: &str) -> Result<Option<Secret>> {
        self.with_slot(profile, |key| {
            if key.is_none() {
                *key = self.store.read(profile)?;
            }
            Ok(key.clone())
        })
    }

    fn has(&self, profile: &str) -> Result<bool> {
        self.with_slot(profile, |key| {
            Ok(key.is_some() || self.store.exists(profile)?)
        })
    }

    fn set(&self, profile: &str, key: &str) -> Result<()> {
        self.with_slot(profile, |cached| {
            *cached = None;
            self.store.write(profile, key)?;
            *cached = Some(Secret::new(key));
            Ok(())
        })
    }

    /// Lock both accounts in a fixed order. The destination must be unused,
    /// so a failed source deletion can safely roll the new entry back.
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let move_key = |src: &mut Option<Secret>, dst: &mut Option<Secret>| {
            if dst.is_some() || self.store.exists(to)? {
                return Err(Error::Keychain("destination account is occupied".into()));
            }
            if src.is_none() {
                *src = self.store.read(from)?;
            }
            if let Some(key) = src.as_ref() {
                self.store.write(to, key.expose())?;
                if let Err(error) = self.store.remove(from) {
                    self.store.remove(to)?;
                    return Err(error);
                }
                *dst = src.take();
            }
            Ok(())
        };
        if from < to {
            self.with_slot(from, |src| self.with_slot(to, |dst| move_key(src, dst)))
        } else {
            self.with_slot(to, |dst| self.with_slot(from, |src| move_key(src, dst)))
        }
    }

    fn delete(&self, profile: &str) -> Result<()> {
        self.with_slot(profile, |key| {
            *key = None;
            self.store.remove(profile)
        })
    }
}

fn failed(e: impl ToString) -> Error {
    Error::Keychain(e.to_string())
}

struct System;

impl System {
    fn entry(service: &str, profile: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(service, &account(profile)).map_err(failed)
    }

    /// A search that returns attributes and not data does not need the item's access
    /// grant, so it does not prompt.
    #[cfg(target_os = "macos")]
    fn has_item(service: &str, profile: &str) -> Result<bool> {
        use security_framework::item::{ItemClass, ItemSearchOptions};
        /// `errSecItemNotFound`
        const NOT_FOUND: i32 = -25300;
        match ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(service)
            .account(&account(profile))
            .load_attributes(true)
            .search()
        {
            Ok(found) => Ok(!found.is_empty()),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    /// Ask for metadata only, including on Secret Service and Credential Manager.
    #[cfg(not(target_os = "macos"))]
    fn has_item(service: &str, profile: &str) -> Result<bool> {
        match Self::entry(service, profile)?.inner.get_attributes() {
            Ok(_) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    /// Change only metadata. The password and the item's access control stay
    /// in the keychain. SecItemUpdate refuses a conflicting destination.
    #[cfg(target_os = "macos")]
    fn rename_legacy(profile: &str) -> Result<()> {
        use security_framework::item::{
            ItemClass, ItemSearchOptions, ItemUpdateOptions, update_item,
        };
        let mut search = ItemSearchOptions::new();
        search
            .class(ItemClass::generic_password())
            .service(LEGACY)
            .account(&account(profile));
        let mut update = ItemUpdateOptions::new();
        update.set_service(SERVICE).set_label(SERVICE);
        update_item(&search, &update).map_err(failed)
    }

    /// Prefer a current item. If migration is denied, keep using the
    /// original. Checking for a key never requests password data.
    fn service(profile: &str) -> Result<Option<&'static str>> {
        if Self::has_item(SERVICE, profile)? {
            return Ok(Some(SERVICE));
        }
        if !Self::has_item(LEGACY, profile)? {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Self::rename_legacy(profile);
            if Self::has_item(SERVICE, profile)? {
                return Ok(Some(SERVICE));
            }
        }
        Ok(Some(LEGACY))
    }
}

impl Store for System {
    fn read(&self, profile: &str) -> Result<Option<Secret>> {
        let Some(service) = Self::service(profile)? else {
            return Ok(None);
        };
        match Self::entry(service, profile)?.get_password() {
            Ok(k) => Ok(Some(Secret::new(k))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    fn exists(&self, profile: &str) -> Result<bool> {
        Ok(Self::service(profile)?.is_some())
    }

    fn write(&self, profile: &str, key: &str) -> Result<()> {
        let service = Self::service(profile)?.unwrap_or(SERVICE);
        Self::entry(service, profile)?
            .set_password(key)
            .map_err(failed)
    }

    fn remove(&self, profile: &str) -> Result<()> {
        // Do not let a legacy duplicate resurface after an explicit delete.
        for service in [LEGACY, SERVICE] {
            if Self::has_item(service, profile)? {
                match Self::entry(service, profile)?.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => {}
                    Err(e) => return Err(failed(e)),
                }
            }
        }
        Ok(())
    }
}

fn system() -> &'static Cached<System> {
    static KEYS: OnceLock<Cached<System>> = OnceLock::new();
    KEYS.get_or_init(|| Cached::new(System))
}

/// `None` when the profile has no stored key. Prompts at most once per profile and
/// process.
pub fn get(profile: &str) -> Result<Option<Secret>> {
    system().get(profile)
}

/// Whether the profile has a stored key. A locked store may require unlocking.
pub fn has(profile: &str) -> Result<bool> {
    system().has(profile)
}

pub fn set(profile: &str, key: &str) -> Result<()> {
    system().set(profile, key)
}

pub fn rename(from: &str, to: &str) -> Result<()> {
    system().rename(from, to)
}

pub fn delete(profile: &str) -> Result<()> {
    system().delete(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    struct Fake {
        items: Mutex<HashMap<String, String>>,
        reads: Arc<AtomicUsize>,
        probes: Arc<AtomicUsize>,
        locked: Option<String>,
    }

    impl Store for Fake {
        fn read(&self, p: &str) -> Result<Option<Secret>> {
            self.reads.fetch_add(1, SeqCst);
            Ok(self.items.lock().unwrap().get(p).cloned().map(Secret::new))
        }
        fn exists(&self, p: &str) -> Result<bool> {
            self.probes.fetch_add(1, SeqCst);
            Ok(self.items.lock().unwrap().contains_key(p))
        }
        fn write(&self, p: &str, k: &str) -> Result<()> {
            self.items.lock().unwrap().insert(p.into(), k.into());
            Ok(())
        }
        fn remove(&self, p: &str) -> Result<()> {
            if self.locked.as_deref() == Some(p) {
                return Err(Error::Keychain("locked".into()));
            }
            self.items.lock().unwrap().remove(p);
            Ok(())
        }
    }

    fn cache(items: &[(&str, &str)]) -> (Cached<Fake>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let fake = Fake::default();
        for (p, k) in items {
            fake.items.lock().unwrap().insert((*p).into(), (*k).into());
        }
        let (reads, probes) = (fake.reads.clone(), fake.probes.clone());
        (Cached::new(fake), reads, probes)
    }

    #[test]
    fn renaming_never_overwrites_another_account_or_leaves_a_copy_on_failure() {
        let (mut c, _, _) = cache(&[("a", "ka"), ("b", "kb")]);
        assert!(c.rename("a", "b").is_err());
        assert_eq!(c.get("b").unwrap().unwrap().expose(), "kb");
        c.store.locked = Some("a".into());
        assert!(c.rename("a", "c").is_err());
        assert!(!c.has("c").unwrap());
        assert_eq!(c.get("a").unwrap().unwrap().expose(), "ka");
        c.store.locked = None;
        c.rename("a", "c").unwrap();
        assert!(!c.has("a").unwrap());
        assert_eq!(c.get("c").unwrap().unwrap().expose(), "ka");
        c.rename("c", "a").unwrap();
        assert!(!c.has("c").unwrap());
        assert_eq!(c.get("a").unwrap().unwrap().expose(), "ka");
    }

    #[test]
    fn many_turns_read_each_profile_once() {
        let (c, reads, _) = cache(&[("a", "ka"), ("b", "kb"), ("unused", "ku")]);
        for _ in 0..50 {
            assert_eq!(c.get("a").unwrap().unwrap().expose(), "ka");
            assert_eq!(c.get("b").unwrap().unwrap().expose(), "kb");
        }
        assert_eq!(reads.load(SeqCst), 2);
    }

    #[test]
    fn concurrent_turns_share_a_single_keychain_read() {
        let (c, reads, _) = cache(&[("a", "key")]);
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    assert_eq!(c.get("a").unwrap().unwrap().expose(), "key");
                });
            }
        });
        assert_eq!(reads.load(SeqCst), 1);
    }

    #[test]
    fn has_never_reads_the_key() {
        let (c, reads, probes) = cache(&[("a", "ka")]);
        assert!(c.has("a").unwrap());
        assert!(!c.has("b").unwrap());
        assert_eq!(reads.load(SeqCst), 0);
        assert_eq!(probes.load(SeqCst), 2);
        c.get("a").unwrap();
        assert!(c.has("a").unwrap());
        assert_eq!(probes.load(SeqCst), 2, "a cached key needs no probe");
    }

    #[test]
    fn set_and_delete_keep_the_copy_in_step() {
        let (c, reads, _) = cache(&[("a", "old")]);
        assert_eq!(c.get("a").unwrap().unwrap().expose(), "old");
        c.set("a", "new").unwrap();
        assert_eq!(c.get("a").unwrap().unwrap().expose(), "new");
        assert_eq!(reads.load(SeqCst), 1, "set keeps the value it wrote");
        c.delete("a").unwrap();
        assert!(c.get("a").unwrap().is_none());
        assert!(!c.has("a").unwrap());
    }

    #[test]
    fn empty_slots_retire_without_detaching_a_waiter() {
        let (cache, _, _) = cache(&[]);
        for i in 0..1_000 {
            let name = i.to_string();
            assert!(!cache.has(&name).unwrap());
            assert!(cache.get(&name).unwrap().is_none());
        }
        assert!(cache.keys.lock().unwrap().is_empty());

        let waiter = cache.slot("a");
        cache.delete("a").unwrap();
        cache.set("a", "new").unwrap();
        assert_eq!(waiter.lock().unwrap().as_ref().unwrap().expose(), "new");
        drop(waiter);
        cache.delete("a").unwrap();
        assert!(cache.keys.lock().unwrap().is_empty());
    }

    #[test]
    fn a_missing_key_is_looked_for_again() {
        let (c, reads, _) = cache(&[]);
        assert!(c.get("a").unwrap().is_none());
        c.store.write("a", "late").unwrap();
        assert_eq!(c.get("a").unwrap().unwrap().expose(), "late");
        assert_eq!(reads.load(SeqCst), 2);
    }
}
