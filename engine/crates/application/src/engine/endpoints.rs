//! Endpoint profiles and roles: the file, the keychain and the endpoint-side lookups.

use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;

use super::{Engine, io};
use api::endpoints::{
    Endpoints, Error, Model, Profile, Role, Roles, presets, same_origin, valid_base_url,
    valid_profile_name,
};
use api::error::{ApiError, ApiResult};
use api::port::{EndpointSelection, KeyStore};
use api::views::*;

fn invalid(field: &str) -> ApiError {
    ApiError::Invalid {
        field: field.into(),
    }
}

fn check_name(name: &str) -> ApiResult<()> {
    valid_profile_name(name)
        .then_some(())
        .ok_or_else(|| invalid("name"))
}

fn check(profile: &Profile) -> ApiResult<()> {
    profile.validate().map_err(|err| {
        invalid(match err {
            Error::InvalidProfileName => "name",
            Error::InvalidAddress => "base_url",
            Error::DuplicateModel | Error::InvalidPrice => "model",
            _ => "profile",
        })
    })
}

/// Never follow a stale staging file or write a partially serialized profile.
fn replace(path: &Path, text: &str) -> ApiResult<()> {
    let tmp = path.with_extension(format!("toml.{}.part", std::process::id()));
    let mut file = File::create_new(&tmp).map_err(io)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    written
        .and_then(|_| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .map_err(io)
}

/// A read guard lives until the saved profile can no longer look up its key.
pub(super) struct Reservation(File, u64);

impl Reservation {
    /// Only an opaque sequence number lives in the lock file. Advance before
    /// the OS call so an interrupted write can never leave stale cache hits.
    fn advance(&self) -> ApiResult<()> {
        let mut file = &self.0;
        file.rewind().map_err(io)?;
        file.write_all(&self.1.wrapping_add(1).to_le_bytes())
            .map_err(io)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // A concurrently starting child may still hold a copy before exec.
        let _ = self.0.unlock();
    }
}

/// Lock a stable sidecar because the endpoint file itself is replaced.
fn reserve(path: &Path, write: bool) -> ApiResult<Reservation> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_added_extension("lock"))
        .map_err(io)?;
    let result = if write {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    result.map_err(|e| match e {
        TryLockError::WouldBlock => ApiError::Busy,
        TryLockError::Error(e) => io(e),
    })?;
    let mut bytes = [0; 8];
    // Lock files created by earlier clients are empty.
    if file.metadata().map_err(io)?.len() != 0 {
        (&file).read_exact(&mut bytes).map_err(io)?;
    }
    Ok(Reservation(file, u64::from_le_bytes(bytes)))
}

fn read(path: &Path) -> ApiResult<(Option<String>, Endpoints)> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let parsed = Endpoints::from_toml(&text).map_err(io)?;
            Ok((Some(text), parsed))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok((None, Endpoints::default())),
        Err(e) => Err(io(e)),
    }
}

pub(super) fn load(path: &Path) -> ApiResult<(Reservation, Endpoints)> {
    let guard = reserve(path, false)?;
    read(path).map(|(_, endpoints)| (guard, endpoints))
}

/// The bridge may build the agent much later, after another client has edited
/// the same home. Recheck under a shared lock at each credential lookup.
pub(super) fn selection(
    path: &Path,
    config: &Endpoints,
    keys: &Arc<dyn KeyStore>,
) -> EndpointSelection {
    let keys = keys.clone();
    let path = path.to_owned();
    EndpointSelection::shared(config.clone(), move |expected| {
        let (guard, current) = load(&path)?;
        if &current != expected {
            return Err(ApiError::Busy);
        }
        keys.observe_revision(guard.1);
        Ok(Box::new(guard))
    })
}

enum KeyEdit<'a> {
    None,
    Set(&'a str, &'a str),
    Remove(&'a str),
    Move(&'a str, &'a str),
}

/// Keep the exact original text for rollback, including user comments.
struct Edit<'a> {
    engine: &'a Engine,
    file: Reservation,
    original: Option<String>,
    next: Endpoints,
}

impl Edit<'_> {
    /// The keychain identifies a profile by name alone. An unclaimed name can
    /// still have a key left by a previous installation or a different home.
    fn check_account(&self, old: Option<&Profile>, new: &Profile) -> ApiResult<()> {
        if let Some(old) = old
            && old.name == new.name
        {
            if same_origin(&old.base_url, &new.base_url) {
                return Ok(());
            }
        } else if self
            .next
            .profiles
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&new.name))
        {
            return Err(invalid("name"));
        }
        if self.engine.ports.keys.exists(&new.name)? {
            return Err(invalid("name"));
        }
        Ok(())
    }

    fn write_key(&self, change: KeyEdit<'_>) -> ApiResult<()> {
        if matches!(change, KeyEdit::None) {
            return Ok(());
        }
        self.file.advance()?;
        let keys = &self.engine.ports.keys;
        match change {
            KeyEdit::Set(name, key) => keys.set(name, key),
            KeyEdit::Remove(name) => keys.delete(name),
            KeyEdit::Move(from, to) => keys.rename(from, to),
            KeyEdit::None => Ok(()),
        }
    }

    /// A key cannot be read back by the application. Finish all fallible
    /// publication work first, then change the key as the last fallible step.
    fn commit(self, change: KeyEdit<'_>) -> ApiResult<()> {
        let text = self.next.to_toml().map_err(|_| invalid("profile"))?;
        let path = self.engine.home.endpoints();
        let ports = &self.engine.ports;
        let previous = self.engine.current_endpoints();
        // A turn may have selected the old profile but not yet bound its key.
        let reassign = previous.profiles.len() != self.next.profiles.len()
            || previous.profiles.iter().any(|old| {
                self.next
                    .profile(&old.name)
                    .is_none_or(|p| !same_origin(&old.base_url, &p.base_url))
            });
        let _pause = reassign.then(|| ports.agent.pause()).transpose()?;
        replace(&path, &text)?;
        let rollback = || match &self.original {
            Some(original) => replace(&path, original),
            None => fs::remove_file(&path).map_err(io),
        };
        if let Err(e) = ports
            .agent
            .set_endpoints(selection(&path, &self.next, &ports.keys))
        {
            rollback()?;
            return Err(e);
        }
        if let Err(e) = self.write_key(change) {
            let restore = ports
                .agent
                .set_endpoints(selection(&path, &previous, &ports.keys));
            rollback()?;
            restore?;
            return Err(e);
        }
        *self
            .engine
            .endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.next;
        Ok(())
    }
}

impl Engine {
    fn edit_endpoints(&self) -> ApiResult<Edit<'_>> {
        if !self.home.can_edit_endpoints() {
            return Err(invalid("profile"));
        }
        let path = self.home.endpoints();
        let file = reserve(&path, true)?;
        let (original, next) = read(&path)?;
        // A stale editor must not set a key on a profile another client replaced.
        if next != self.current_endpoints() {
            return Err(ApiError::Busy);
        }
        Ok(Edit {
            engine: self,
            file,
            original,
            next,
        })
    }

    pub(super) fn endpoint_reader(&self) -> ApiResult<Reservation> {
        let (guard, endpoints) = load(&self.home.endpoints())?;
        if endpoints != self.current_endpoints() {
            return Err(ApiError::Busy);
        }
        self.ports.keys.observe_revision(guard.1);
        Ok(guard)
    }

    pub(super) fn saved_profile(&self, name: &str) -> ApiResult<(Reservation, Profile)> {
        check_name(name)?;
        let guard = self.endpoint_reader()?;
        let profile = self
            .current_endpoints()
            .profile(name)
            .cloned()
            .ok_or(ApiError::NotFound)?;
        Ok((guard, profile))
    }

    pub(crate) fn endpoints_view(&self) -> ApiResult<EndpointsView> {
        let _access = self.endpoint_reader()?;
        let e = self.current_endpoints();
        Ok(EndpointsView {
            profiles: e
                .profiles
                .iter()
                .map(|p| {
                    Ok(ProfileView {
                        profile: p.clone(),
                        has_key: self.ports.keys.exists(&p.name)?,
                        can_remove: e.roles.as_ref().is_none_or(|roles| {
                            let Roles {
                                chat,
                                host,
                                tts,
                                persona,
                            } = roles;
                            [Some(chat), host.as_ref(), tts.as_ref(), persona.as_ref()]
                                .into_iter()
                                .flatten()
                                .all(|role| role.profile != p.name)
                        }),
                    })
                })
                .collect::<ApiResult<_>>()?,
            roles: e.roles.map(Into::into),
            presets: presets(),
        })
    }

    pub(crate) fn setup_endpoint_impl(&self, setup: EndpointSetup) -> ApiResult<()> {
        let id = |text: &str, field: &str| {
            let t = text.trim();
            if t.is_empty() || t.chars().any(char::is_whitespace) {
                Err(invalid(field))
            } else {
                Ok(t.to_owned())
            }
        };
        let model = id(&setup.model, "model")?;
        let host_model = setup
            .host_model
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(|m| id(m, "host_model"))
            .transpose()?;
        let name = setup.name.trim().to_owned();
        let key = setup
            .key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty());
        check_name(&name)?;
        if !valid_base_url(&setup.base_url) {
            return Err(invalid("base_url"));
        }
        let mut edit = self.edit_endpoints()?;
        let old = edit.next.profile(&name);
        let mut profile = old.cloned().unwrap_or(Profile {
            name: name.clone(),
            base_url: String::new(),
            wire_api: setup.wire_api,
            models: Vec::new(),
        });
        profile.base_url = setup.base_url.trim().to_owned();
        profile.wire_api = setup.wire_api;
        for m in [Some(&model), host_model.as_ref()].into_iter().flatten() {
            if !profile.models.iter().any(|known| &known.id == m) {
                profile.models.push(Model {
                    id: m.clone(),
                    ..Model::default()
                });
            }
        }
        check(&profile)?;
        edit.check_account(old, &profile)?;
        let e = &mut edit.next;
        let role = |m: &String| Role {
            profile: name.clone(),
            model: m.clone(),
            reasoning: None,
        };
        match e.profiles.iter().position(|p| p.name == name) {
            Some(at) => e.profiles[at] = profile,
            None => e.profiles.push(profile),
        }
        let chat = role(&model);
        let host = host_model.as_ref().map(role);
        match e.roles.as_mut() {
            Some(r) => {
                r.chat = chat;
                r.host = host;
            }
            None => {
                e.roles = Some(Roles {
                    chat,
                    host,
                    tts: None,
                    persona: None,
                })
            }
        }
        edit.commit(key.map_or(KeyEdit::None, |key| KeyEdit::Set(&name, key)))
    }

    pub(crate) fn add_profile_impl(&self, profile: Profile) -> ApiResult<()> {
        check(&profile)?;
        let mut edit = self.edit_endpoints()?;
        edit.check_account(None, &profile)?;
        edit.next.profiles.push(profile);
        edit.commit(KeyEdit::None)
    }

    pub(crate) fn update_profile_impl(&self, name: &str, profile: Profile) -> ApiResult<()> {
        check_name(name)?;
        check(&profile)?;
        let mut edit = self.edit_endpoints()?;
        let at = edit
            .next
            .profiles
            .iter()
            .position(|p| p.name == name)
            .ok_or(ApiError::NotFound)?;
        let old = &edit.next.profiles[at];
        edit.check_account(Some(old), &profile)?;
        let same_server = same_origin(&old.base_url, &profile.base_url);
        let target = profile.name.clone();
        let renamed = target != name;
        if renamed {
            for role in edit.next.roles.iter_mut().flat_map(|r| {
                [
                    Some(&mut r.chat),
                    r.host.as_mut(),
                    r.tts.as_mut(),
                    r.persona.as_mut(),
                ]
                .into_iter()
                .flatten()
            }) {
                if role.profile == name {
                    role.profile.clone_from(&target);
                }
            }
        }
        edit.next.profiles[at] = profile;
        edit.commit(if !renamed {
            KeyEdit::None
        } else if same_server {
            KeyEdit::Move(name, &target)
        } else {
            KeyEdit::Remove(name)
        })
    }

    pub(crate) fn remove_profile_impl(&self, name: &str) -> ApiResult<()> {
        check_name(name)?;
        let mut edit = self.edit_endpoints()?;
        if edit.next.profile(name).is_none() {
            return Err(ApiError::NotFound);
        }
        // Validation rejects removal of a profile still referenced by any role.
        edit.next.profiles.retain(|p| p.name != name);
        edit.commit(KeyEdit::Remove(name))
    }

    /// The terminal wizard can list models before saving the profile or its key.
    pub async fn models_for_setup(&self, profile: &Profile, key: &str) -> ApiResult<Vec<String>> {
        check(profile)?;
        self.ports.llm.models_for_setup(profile, key.trim()).await
    }

    pub(crate) async fn fetch_models_impl(&self, name: &str) -> ApiResult<Vec<String>> {
        let (_access, profile) = self.saved_profile(name)?;
        self.ports.llm.models(&profile).await
    }

    pub(crate) fn set_key_impl(&self, profile: &str, key: &str) -> ApiResult<()> {
        check_name(profile)?;
        let edit = self.edit_endpoints()?;
        if edit.next.profile(profile).is_none() {
            return Err(ApiError::NotFound);
        }
        let key = key.trim();
        if key.is_empty() {
            return Err(invalid("key"));
        }
        edit.write_key(KeyEdit::Set(profile, key))
    }

    pub(crate) fn set_role_impl(&self, kind: RoleKind, role: Option<Role>) -> ApiResult<()> {
        let mut edit = self.edit_endpoints()?;
        let e = &mut edit.next;
        if let Some(r) = &role
            && e.profile(&r.profile).is_none()
        {
            return Err(invalid("profile"));
        }
        match (kind, role) {
            (RoleKind::Chat, Some(chat)) => match e.roles.as_mut() {
                Some(r) => r.chat = chat,
                None => {
                    e.roles = Some(Roles {
                        chat,
                        host: None,
                        tts: None,
                        persona: None,
                    })
                }
            },
            (RoleKind::Host, host) => match e.roles.as_mut() {
                Some(r) => r.host = host,
                None if host.is_none() => {}
                None => return Err(invalid("chat")),
            },
            // Only read-aloud and the host can be unset; the chat role is replaced, not removed.
            (RoleKind::Chat, None) => return Err(invalid("role")),
            (RoleKind::Tts, tts) => match e.roles.as_mut() {
                Some(r) => r.tts = tts,
                None if tts.is_none() => {}
                None => return Err(invalid("chat")),
            },
        }
        edit.commit(KeyEdit::None)
    }
}
