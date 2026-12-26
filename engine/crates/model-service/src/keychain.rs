//! Profile keys in the system keychain: service `sermo`, account `profile.<name>`.
//! A key is never read from the environment or a file, and never printed.
//!
//! Each read of a legacy keychain item can raise a macOS password prompt, so a key is
//! cached per runtime and server origin. Changing a key or reassigning an account
//! invalidates the cached value. Asking whether a key exists (`has`) requests only attributes.
//! A locked desktop credential store may still prompt for an unlock.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use llm::{Error, Result, Secret};

pub const SERVICE: &str = "sermo";
const LEGACY: &str = "dramatis";

pub fn account(profile: &str) -> String {
    format!("profile.{profile}")
}

/// Where keys are kept. The system keychain in production, a fake in tests.
pub(crate) trait Store: Send + Sync {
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
struct Entry {
    origin: String,
    revision: u64,
    secret: Secret,
}

type Slot = Arc<Mutex<Option<Entry>>>;

/// A store with the keys it has read held in memory. Absent keys are not remembered:
/// another process (the app, the terminal client) may add one at any time, and looking
/// for a missing item never prompts.
pub(crate) struct Cached<S> {
    store: S,
    revision: AtomicU64,
    keys: Mutex<HashMap<String, Slot>>,
}

impl<S: Store> Cached<S> {
    pub(crate) fn new(store: S) -> Self {
        Self {
            store,
            revision: AtomicU64::new(0),
            keys: Mutex::default(),
        }
    }

    pub(crate) fn observe_revision(&self, revision: u64) {
        self.revision.store(revision, Ordering::Release);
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
        operation: impl FnOnce(&mut Option<Entry>) -> Result<T>,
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

    pub(crate) fn get_at(&self, profile: &str, origin: &str) -> Result<Option<Secret>> {
        self.with_slot(profile, |cached| {
            let revision = self.revision.load(Ordering::Acquire);
            if let Some(entry) = cached
                && entry.revision == revision
                && entry.origin == origin
            {
                return Ok(Some(entry.secret.clone()));
            }
            *cached = None;
            let secret = self.store.read(profile)?;
            if let Some(key) = &secret {
                *cached = Some(Entry {
                    origin: origin.to_owned(),
                    revision,
                    secret: key.clone(),
                });
            }
            Ok(secret)
        })
    }

    pub(crate) fn has(&self, profile: &str) -> Result<bool> {
        self.with_slot(profile, |cached| {
            // A different client may have moved the item without notifying us.
            let present = self.store.exists(profile)?;
            if !present {
                *cached = None;
            }
            Ok(present)
        })
    }

    pub(crate) fn set(&self, profile: &str, key: &str) -> Result<()> {
        self.with_slot(profile, |cached| {
            *cached = None;
            self.store.write(profile, key)
        })
    }

    /// Lock both accounts in a fixed order. The destination must be unused,
    /// so a failed source deletion can safely roll the new entry back.
    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let move_key = |src: &mut Option<Entry>, dst: &mut Option<Entry>| {
            *src = None;
            *dst = None;
            if self.store.exists(to)? {
                return Err(Error::Keychain("destination account is occupied".into()));
            }
            if let Some(key) = self.store.read(from)? {
                self.store.write(to, key.expose())?;
                if let Err(error) = self.store.remove(from) {
                    self.store.remove(to)?;
                    return Err(error);
                }
            }
            Ok(())
        };
        if from < to {
            self.with_slot(from, |src| self.with_slot(to, |dst| move_key(src, dst)))
        } else {
            self.with_slot(to, |dst| self.with_slot(from, |src| move_key(src, dst)))
        }
    }

    pub(crate) fn delete(&self, profile: &str) -> Result<()> {
        self.with_slot(profile, |key| {
            *key = None;
            self.store.remove(profile)
        })
    }
}

fn failed(e: impl ToString) -> Error {
    Error::Keychain(e.to_string())
}

/// A host that supplies a transport can run without an OS credential backend.
#[derive(Default)]
pub(crate) struct Memory(Mutex<HashMap<String, Secret>>);

impl Store for Memory {
    fn read(&self, profile: &str) -> Result<Option<Secret>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(profile)
            .cloned())
    }

    fn exists(&self, profile: &str) -> Result<bool> {
        Ok(self.read(profile)?.is_some())
    }

    fn write(&self, profile: &str, key: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(profile.into(), Secret::new(key));
        Ok(())
    }

    fn remove(&self, profile: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(profile);
        Ok(())
    }
}

pub(crate) struct System;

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

#[cfg(test)]
mod tests {
    use super::*;
    const SERVER: &str = "https://example.invalid";
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[derive(Clone, Default)]
    struct Fake {
        items: Arc<Mutex<HashMap<String, String>>>,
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

    #[tokio::test]
    async fn a_reopened_profile_and_settings_probe_never_reuse_another_servers_cached_key() {
        use crate::ports::{Keys, Models};
        use api::endpoints::{Profile, WireApi};
        use api::port::LlmPort;
        use api::views::TestFailure;
        use llm::{Llm, MemoryTransport, Retry};

        let store = Fake::default();
        let current = Arc::new(Keys(Cached::new(store.clone())));
        let writer = Cached::new(store.clone());
        let network = Arc::new(MemoryTransport::new([]));
        let client = model::Client::new(Llm::new(network.clone(), Retry::none()), current.clone());
        let settings = Models {
            client: client.clone(),
        };
        let mut profile = Profile {
            name: "shared".into(),
            base_url: "https://first.invalid/v1".into(),
            wire_api: WireApi::Chat,
            models: vec![],
        };
        writer.set("shared", "first").unwrap();
        assert!(client.bind(&profile, "m").unwrap().has_key());
        profile.base_url = "https://FIRST.invalid:443/gateway?tenant=two".into();
        assert!(client.bind(&profile, "m").unwrap().has_key());
        assert_eq!(store.reads.load(SeqCst), 1);

        // A second runtime moves the first account and reuses its old name.
        writer.rename("shared", "moved").unwrap();
        profile.base_url = "https://second.invalid/v1".into();
        assert_eq!(
            settings.probe(&profile, "m").await.unwrap().failure,
            Some(TestFailure::Key)
        );
        assert!(network.sent().is_empty());
        assert!(!client.bind(&profile, "m").unwrap().has_key());
        assert!(!current.0.has("shared").unwrap());

        // A fresh runtime gets its own cache. The original instance also
        // consults the store again instead of reusing the first entry.
        writer.set("shared", "second").unwrap();
        let reopened = Cached::new(store);
        for cache in [&current.0, &reopened] {
            assert_eq!(
                cache
                    .get_at("shared", "https://second.invalid")
                    .unwrap()
                    .unwrap()
                    .expose(),
                "second"
            );
        }
    }

    #[test]
    fn a_revision_change_refreshes_warm_keys_even_for_the_same_origin() {
        use api::port::KeyStore;
        let (cache, reads, _) = cache(&[("a", "initial")]);
        let writer = Cached::new(cache.store.clone());
        let reader = crate::ports::Keys(cache);
        reader.observe_revision(1);
        let get = || reader.0.get_at("a", SERVER).unwrap().unwrap();
        assert_eq!(get().expose(), "initial");
        reader.observe_revision(1);
        assert_eq!(get().expose(), "initial");
        assert_eq!(reads.load(SeqCst), 1);
        writer.set("a", "updated").unwrap();
        reader.observe_revision(2);
        assert_eq!(get().expose(), "updated");
        assert_eq!(reads.load(SeqCst), 2);
    }

    #[test]
    fn a_rename_uses_the_current_store_value_after_an_external_change() {
        let (c, _, _) = cache(&[("a", "previous")]);
        c.get_at("a", "https://first.invalid").unwrap();
        c.store.write("a", "current").unwrap();
        c.rename("a", "b").unwrap();
        assert_eq!(c.store.read("b").unwrap().unwrap().expose(), "current");
    }

    #[test]
    fn renaming_never_overwrites_another_account_or_leaves_a_copy_on_failure() {
        let (mut c, _, _) = cache(&[("a", "ka"), ("b", "kb")]);
        assert!(c.rename("a", "b").is_err());
        assert_eq!(c.get_at("b", SERVER).unwrap().unwrap().expose(), "kb");
        c.store.locked = Some("a".into());
        assert!(c.rename("a", "c").is_err());
        assert!(!c.has("c").unwrap());
        assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "ka");
        c.store.locked = None;
        c.rename("a", "c").unwrap();
        assert!(!c.has("a").unwrap());
        assert_eq!(c.get_at("c", SERVER).unwrap().unwrap().expose(), "ka");
        c.rename("c", "a").unwrap();
        assert!(!c.has("c").unwrap());
        assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "ka");
    }

    #[test]
    fn many_turns_read_each_profile_once() {
        let (c, reads, _) = cache(&[("a", "ka"), ("b", "kb"), ("unused", "ku")]);
        for _ in 0..50 {
            assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "ka");
            assert_eq!(c.get_at("b", SERVER).unwrap().unwrap().expose(), "kb");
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
                    assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "key");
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
        c.get_at("a", SERVER).unwrap();
        assert!(c.has("a").unwrap());
        assert_eq!(
            probes.load(SeqCst),
            3,
            "account ownership may change in another client"
        );
    }

    #[test]
    fn set_and_delete_keep_the_copy_in_step() {
        let (c, reads, _) = cache(&[("a", "old")]);
        assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "old");
        c.set("a", "new").unwrap();
        assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "new");
        assert_eq!(
            reads.load(SeqCst),
            2,
            "a write invalidates the scoped entry"
        );
        c.delete("a").unwrap();
        assert!(c.get_at("a", SERVER).unwrap().is_none());
        assert!(!c.has("a").unwrap());
    }

    #[test]
    fn empty_slots_retire_without_detaching_a_waiter() {
        let (cache, _, _) = cache(&[]);
        for i in 0..1_000 {
            let name = i.to_string();
            assert!(!cache.has(&name).unwrap());
            assert!(cache.get_at(&name, SERVER).unwrap().is_none());
        }
        assert!(cache.keys.lock().unwrap().is_empty());

        let waiter = cache.slot("a");
        cache.delete("a").unwrap();
        cache.set("a", "new").unwrap();
        cache.get_at("a", SERVER).unwrap();
        assert_eq!(
            waiter.lock().unwrap().as_ref().unwrap().secret.expose(),
            "new"
        );
        drop(waiter);
        cache.delete("a").unwrap();
        assert!(cache.keys.lock().unwrap().is_empty());
    }

    #[test]
    fn a_missing_key_is_looked_for_again() {
        let (c, reads, _) = cache(&[]);
        assert!(c.get_at("a", SERVER).unwrap().is_none());
        c.store.write("a", "late").unwrap();
        assert_eq!(c.get_at("a", SERVER).unwrap().unwrap().expose(), "late");
        assert_eq!(reads.load(SeqCst), 2);
    }
}
