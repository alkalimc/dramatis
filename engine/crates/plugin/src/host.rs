//! The plugin host: discovery, the enabled list, process supervision and the hooks.
//!
//! Every call into a plugin is blocking, bounded by a timeout and isolated: a failure of
//! any kind is returned to the caller as "no contribution", never as an error that could
//! stop a turn. A plugin that fails [`FAILURES_MAX`] times in a row is stopped until the
//! user turns it off and on again.
//!
//! Callers on an async executor reach these through a worker thread (the agent's
//! `plugins` module); nothing here waits on a lock for longer than one call.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use plugin_api::{
    Broker, Context, Hooks, Invocation, Notification, PackInfo, Settings, Signal, ToolError,
};
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering},
};

mod exchange;
use exchange::Delivery;
pub use plugin_api::{Error, Listing, MESSAGE_CHARS, ToolDecl, clip};
use serde_json::{Value, json};

use crate::manifest::{Audience, Hook, Manifest, TOOL_SEP};
use crate::process::{Fail, Proc, START_TIMEOUT};

/// The file in the plugins folder that lists the enabled plugins.
pub const ENABLED_FILE: &str = "enabled.toml";
/// Consecutive failures after which a plugin is stopped.
pub const FAILURES_MAX: u32 = 3;
/// How long a read of the plugins folder is reused.
const REFRESH: Duration = Duration::from_millis(1000);
/// What one hook may spend on all plugins together, per turn.
const BUDGET: Duration = Duration::from_millis(4000);
/// Pending notifications. Leave room for final messages and state changes.
const EVENTS_QUEUE: usize = 256;

/// Lines one plugin may add to a turn, the longest line, and all plugins' lines together.
pub const LINES_MAX: usize = 5;
pub const LINE_CHARS: usize = 400;
pub const LINES_TOTAL_CHARS: usize = 1500;
/// Longest text a tool or a post-processor returns, in characters.
pub const OUTPUT_CHARS: usize = 8000;

#[derive(Default)]
struct Health {
    failures: u32,
    stopped: bool,
    last: Option<String>,
}

#[derive(Default)]
struct Slot {
    // A queued turn must also respect its hook deadline.
    proc: parking_lot::Mutex<Option<Proc>>,
    health: Mutex<Health>,
}

struct Found {
    /// Suppress events queued before the plugin was enabled or changed scope.
    since: Option<Instant>,
    folder: String,
    manifest: Result<Manifest, String>,
    active: Option<Arc<Manifest>>,
}

type Grants = BTreeMap<String, BTreeSet<String>>;

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Preferences {
    #[serde(default)]
    grants: Grants,
    /// Persist through disable/enable cycles, even across different clients.
    #[serde(default)]
    revision: BTreeMap<String, u64>,
}

impl Preferences {
    fn active(&self, m: &Manifest) -> Option<Manifest> {
        let mut active = m.restricted(self.grants.get(&m.name)?);
        active.approval_revision = self.revision.get(&m.name).copied().unwrap_or_default();
        Some(active)
    }
}

#[derive(Default)]
struct Snapshot {
    at: Option<Instant>,
    found: Vec<Found>,
    enabled: Grants,
}

struct Inner {
    dir: PathBuf,
    logs: Option<PathBuf>,
    version: String,
    terminal: bool,
    broker: OnceLock<Weak<dyn Broker>>,
    settings: Mutex<()>,
    snapshot: Mutex<Snapshot>,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

/// The plugins of one home. Cheap to share behind an `Arc`.
pub struct Host {
    inner: Arc<Inner>,
    events: OnceLock<crate::queue::Sender<(Instant, Delivery)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One line of text from a plugin: control characters become spaces, the ends are trimmed.
fn one_line(s: &str, max: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    clip(flat.trim(), max)
}

impl Host {
    /// The plugins in `dir` (`$SERMO_HOME/plugins`, which may not exist). `logs` is
    /// where each plugin's stderr goes, `plugin-<name>.log`. `version` is the app's.
    pub fn new(dir: PathBuf, logs: Option<PathBuf>, version: &str) -> Self {
        Self::for_client(dir, logs, version, false)
    }
    pub fn for_client(dir: PathBuf, logs: Option<PathBuf>, version: &str, terminal: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                logs,
                version: version.to_owned(),
                terminal,
                broker: OnceLock::new(),
                settings: Mutex::default(),
                snapshot: Mutex::default(),
                slots: Mutex::default(),
            }),
            events: OnceLock::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    // ---- discovery and settings ----

    /// Every folder of the plugins folder with its state, read afresh.
    pub fn list(&self, pack: Option<&PackInfo>) -> Vec<Listing> {
        self.inner.refresh(true);
        let snap = lock(&self.inner.snapshot);
        snap.found
            .iter()
            .map(|f| {
                let enabled = snap.enabled.contains_key(&f.folder);
                let status = lock(&self.inner.slot(&f.folder).health).last.clone();
                match &f.manifest {
                    Ok(m) => Listing {
                        name: f.folder.clone(),
                        version: m.version.clone(),
                        description: m.description.clone(),
                        hooks: m.hooks.iter().map(|h| h.name().to_owned()).collect(),
                        tools: m.tools.iter().map(|t| m.full_name(t)).collect(),
                        enabled,
                        requested: m.requested(),
                        granted: f.active.as_ref().map(|m| m.requested()).unwrap_or_default(),
                        inactive: m.inactive(&self.inner.version, pack),
                        problem: None,
                        status: enabled.then_some(status).flatten(),
                    },
                    Err(e) => Listing {
                        name: f.folder.clone(),
                        version: String::new(),
                        description: String::new(),
                        hooks: Vec::new(),
                        tools: Vec::new(),
                        enabled,
                        inactive: None,
                        requested: Vec::new(),
                        granted: Vec::new(),
                        problem: Some(e.clone()),
                        status: None,
                    },
                }
            })
            .collect()
    }

    /// Explicitly grant every scope of the current manifest. Interactive clients
    /// always pass the reviewed list through Settings::configure instead.
    #[cfg(feature = "test-support")]
    pub fn set_enabled(&self, name: &str, on: bool) -> Result<(), Error> {
        let grants = self
            .list(None)
            .into_iter()
            .find(|p| p.name == name)
            .map(|p| p.requested)
            .unwrap_or_default();
        self.configure(name, on, &grants)
    }

    pub fn configure(&self, name: &str, on: bool, grants: &[String]) -> Result<(), Error> {
        // Serialize the whole read-modify-write, including the shared temporary file.
        let _settings = lock(&self.inner.settings);
        let file = self
            .inner
            .approval_file()
            .map_err(|e| Error::Io(e.to_string()))?;
        file.lock().map_err(|e| Error::Io(e.to_string()))?;
        self.inner.refresh(true);
        let mut enabled = {
            let snap = lock(&self.inner.snapshot);
            match snap.found.iter().find(|f| f.folder == name) {
                None => return Err(Error::Unknown(name.into())),
                Some(Found {
                    manifest: Err(e), ..
                }) if on => return Err(Error::Invalid(e.clone())),
                Some(Found {
                    manifest: Ok(m), ..
                }) if on => {
                    let requested = m.requested();
                    if grants.iter().any(|scope| !requested.contains(scope))
                        || m.restricted(&grants.iter().cloned().collect()).is_empty()
                    {
                        return Err(Error::Invalid("Review the current permissions".into()));
                    }
                }
                Some(_) => {}
            }
            self.inner.read_enabled()?
        };
        if on {
            enabled
                .grants
                .insert(name.to_owned(), grants.iter().cloned().collect());
        } else {
            enabled.grants.remove(name);
        }
        let revision = enabled.revision.entry(name.into()).or_default();
        *revision = revision
            .checked_add(1)
            .ok_or_else(|| Error::Invalid("approval counter exhausted".into()))?;
        self.inner.write_enabled(&enabled)?;
        // A concurrent spawn can transiently inherit a duplicate descriptor
        // until exec. Release explicitly so our first read cannot hit WouldBlock.
        file.unlock().map_err(|e| Error::Io(e.to_string()))?;
        drop(file);
        self.inner.refresh(true);
        let slot = self.inner.slot(name);
        let mut proc = slot.proc.lock();
        *proc = None;
        *lock(&slot.health) = Health::default();
        Ok(())
    }

    /// The tools of enabled plugins offered to `session` (`Host` or `Persons`), in a
    /// fixed order: by plugin name, then as declared. Starts no process.
    pub fn tools(&self, session: Audience, pack: &PackInfo) -> Vec<ToolDecl> {
        self.inner
            .enabled_manifests(None)
            .iter()
            .filter(|m| {
                !m.tools.is_empty()
                    && m.inactive(&self.inner.version, Some(pack)).is_none()
                    && self.inner.approval(m).is_ok()
            })
            .flat_map(|m| {
                m.tools
                    .iter()
                    .filter(move |t| t.audience.includes(session))
                    .map(move |t| ToolDecl {
                        name: m.full_name(t),
                        description: t.description.clone(),
                        parameters: t.parameters.clone(),
                    })
            })
            .collect()
    }

    /// Whether `name` has the shape of a plugin tool's (`<plugin>__<tool>`).
    pub fn is_tool_name(name: &str) -> bool {
        plugin_api::is_tool_name(name)
    }

    // ---- hooks ----

    /// Short lines for the current entry only.
    pub fn prompt_lines(&self, text: &str, context: &dyn Context) -> Vec<String> {
        let deadline = Instant::now() + BUDGET;
        let mut all = Vec::new();
        let mut room = LINES_TOTAL_CHARS;
        for m in self.inner.hooked(Hook::Prompt, context.pack(), None) {
            if Instant::now() >= deadline || room == 0 {
                break;
            }
            let params = json!({"text":clip(text, MESSAGE_CHARS),
                "context":m.context(context)});
            let Ok(reply) = self.inner.request(&m, "prompt", params, deadline, context) else {
                continue;
            };
            let Some(lines) = reply.get("lines").and_then(Value::as_array) else {
                continue;
            };
            for line in lines.iter().filter_map(Value::as_str).take(LINES_MAX) {
                let line = one_line(line, LINE_CHARS.min(room));
                if line.is_empty() {
                    continue;
                }
                room = room.saturating_sub(line.chars().count());
                all.push(line);
            }
        }
        all
    }

    /// The `tool_result` hook: each plugin in turn may replace the result. A plugin that
    /// fails, or answers without an `output`, leaves it as it was.
    pub fn tool_result(
        &self,
        tool: &str,
        arguments: &str,
        output: String,
        context: &dyn Context,
    ) -> String {
        let deadline = Instant::now() + BUDGET;
        let arguments = serde_json::from_str::<Value>(arguments)
            .unwrap_or_else(|_| Value::String(clip(arguments, OUTPUT_CHARS)));
        let mut output = output;
        for m in self.inner.hooked(Hook::ToolResult, context.pack(), None) {
            if Instant::now() >= deadline {
                break;
            }
            let fields = m.context(context);
            let params = json!({
                "tool": tool,
                "arguments": arguments,
                "output": clip(&output, OUTPUT_CHARS),
                "context": fields,
            });
            if let Ok(reply) = self
                .inner
                .request(&m, "tool_result", params, deadline, context)
                && let Some(new) = reply.get("output").and_then(Value::as_str)
            {
                output = clip(new, OUTPUT_CHARS);
            }
        }
        output
    }

    /// Call a tool a plugin added, by the name the model sees. `arguments` is the model's
    /// JSON. Fails with `Off` if the tool is unavailable to this session.
    pub fn call_tool(
        &self,
        session: Audience,
        name: &str,
        arguments: &str,
        context: &dyn Context,
    ) -> Result<String, Fail> {
        let (plugin, tool) = name.split_once(TOOL_SEP).ok_or(Fail::Off)?;
        let m = self
            .inner
            .enabled_manifests(None)
            .into_iter()
            .find(|m| {
                m.name == plugin
                    && m.inactive(&self.inner.version, Some(context.pack()))
                        .is_none()
                    && m.tools
                        .iter()
                        .any(|t| t.name == tool && t.audience.includes(session))
            })
            .ok_or(Fail::Off)?;
        let fields = m.context(context);
        let arguments = serde_json::from_str::<Value>(arguments)
            .map_err(|e| Fail::BadReply(format!("arguments: {e}")))?;
        if !arguments.is_object() {
            return Err(Fail::BadReply("expected an arguments object".into()));
        }
        let params = json!({"tool": tool, "arguments": arguments, "context": fields});
        let deadline = Instant::now() + START_TIMEOUT + m.timeout;
        let reply = self.inner.request(&m, "tool", params, deadline, context)?;
        match reply.get("output").and_then(Value::as_str) {
            Some(s) => Ok(clip(s, OUTPUT_CHARS)),
            None => Err(Fail::BadReply("the reply has no `output` text".into())),
        }
    }

    /// Notifications never wait on a process or a directory scan.
    pub fn notify(&self, event: Notification) {
        let hook = event.hook;
        if matches!(hook, Hook::Prompt | Hook::ToolResult) || !self.interested(hook) {
            return;
        }
        self.enqueue(
            Delivery::Agent(self.inner.epoch(), event),
            hook == Hook::MessageDelta,
        );
    }
}

impl Settings for Host {
    fn publish(&self, signal: Signal) {
        self.enqueue(Delivery::App(signal), false);
    }
    fn loaded(&self, plugin: &str, instance: u64) -> bool {
        self.inner
            .enabled_manifests(None)
            .iter()
            .any(|m| m.name == plugin && m.instance == instance)
    }
    fn active_revision(&self, plugin: &str, pack: &PackInfo) -> Option<u64> {
        self.inner
            .enabled_manifests(None)
            .iter()
            .find(|m| {
                m.name == plugin
                    && m.inactive(&self.inner.version, Some(pack)).is_none()
                    && self.inner.approval(m).is_ok()
            })
            .map(|m| m.instance)
    }
    fn list(&self, pack: Option<&PackInfo>) -> Vec<Listing> {
        Host::list(self, pack)
    }

    fn configure(&self, name: &str, on: bool, grants: &[String]) -> Result<(), Error> {
        Host::configure(self, name, on, grants)
    }
}

impl Hooks for Host {
    fn interested(&self, hook: Hook) -> bool {
        // Never block the caller on a directory rescan. A stale snapshot is checked
        // again by the worker that actually runs the hook.
        let Ok(snap) = self.inner.snapshot.try_lock() else {
            return true;
        };
        snap.at.is_none_or(|at| at.elapsed() >= REFRESH)
            || snap.found.iter().any(|f| {
                f.active
                    .as_ref()
                    .is_some_and(|m| m.takes(hook) || m.reacts(hook))
            })
    }

    fn tools(&self, session: Audience, pack: &PackInfo) -> Vec<ToolDecl> {
        Host::tools(self, session, pack)
    }

    fn prompt_lines(&self, text: &str, context: &dyn Context) -> Vec<String> {
        Host::prompt_lines(self, text, context)
    }

    fn tool_result(
        &self,
        tool: &str,
        arguments: &str,
        output: String,
        context: &dyn Context,
    ) -> String {
        Host::tool_result(self, tool, arguments, output, context)
    }

    fn call_tool(
        &self,
        session: Audience,
        name: &str,
        arguments: &str,
        context: &dyn Context,
    ) -> Result<String, ToolError> {
        Host::call_tool(self, session, name, arguments, context).map_err(|e| match e {
            Fail::Plugin(why) => ToolError::Refused(why),
            _ => ToolError::Unavailable,
        })
    }

    fn notify(&self, event: Notification) {
        Host::notify(self, event);
    }
}

impl Inner {
    fn slot(&self, name: &str) -> Arc<Slot> {
        lock(&self.slots)
            .entry(name.to_owned())
            .or_default()
            .clone()
    }

    fn approval_file(&self) -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.dir.join(".permissions.lock"))
    }

    fn read_enabled(&self) -> Result<Preferences, Error> {
        match std::fs::read_to_string(self.dir.join(ENABLED_FILE)) {
            Ok(text) => toml::from_str::<Preferences>(&text).map_err(|e| Error::Io(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Preferences::default()),
            Err(e) => Err(Error::Io(e.to_string())),
        }
    }

    fn manifest(&self, path: &std::path::Path) -> Result<Manifest, String> {
        let mut m = Manifest::load(path)?;
        m.capabilities.terminal = self.terminal;
        Ok(m)
    }

    /// Never hold this shared lock while awaiting a child reply.
    fn approval(&self, m: &Arc<Manifest>) -> Result<std::fs::File, Fail> {
        let file = self.approval_file().map_err(|_| Fail::Off)?;
        file.try_lock_shared().map_err(|_| Fail::Off)?;
        let grants = self.read_enabled().map_err(|_| Fail::Off)?;
        let mut current = self
            .manifest(&self.dir.join(&m.name))
            .map_err(|_| Fail::Off)?;
        current.instance = m.instance;
        if !self.live(m) || grants.active(&current).as_ref() != Some(m.as_ref()) {
            return Err(Fail::Off);
        }
        Ok(file)
    }

    fn write_enabled(&self, enabled: &Preferences) -> Result<(), Error> {
        let io = |e: std::io::Error| Error::Io(e.to_string());
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        let text = toml::to_string(enabled).map_err(|e| Error::Io(e.to_string()))?;
        let tmp = self
            .dir
            .join(format!("{ENABLED_FILE}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, self.dir.join(ENABLED_FILE)).map_err(io)
    }

    /// Read the folder again if the last read is old (or `force`). A plugin that is no
    /// longer enabled, or whose folder is gone, loses its process.
    fn refresh(&self, force: bool) {
        let mut snap = lock(&self.snapshot);
        if !force && snap.at.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                let path = e.path();
                let Some(folder) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !path.is_dir() || folder.starts_with('.') {
                    continue;
                }
                found.push(Found {
                    since: None,
                    folder: folder.to_owned(),
                    manifest: self.manifest(&path),
                    active: None,
                });
            }
        }
        found.sort_by(|a, b| a.folder.cmp(&b.folder));
        let enabled = self.read_enabled().unwrap_or_default();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        for f in &mut found {
            let prior = snap.found.iter().find(|prev| prev.folder == f.folder);
            f.active = f
                .manifest
                .as_ref()
                .ok()
                .and_then(|m| enabled.active(m))
                .map(|mut active| {
                    active.instance = prior
                        .and_then(|f| f.active.as_ref())
                        .map_or(0, |m| m.instance);
                    Arc::new(active)
                });
            if let Some(prev) = prior
                && prev.manifest == f.manifest
                && prev.active == f.active
            {
                f.active = prev.active.clone();
                f.since = prev.since;
            } else {
                if let Some(m) = f.active.as_mut() {
                    Arc::make_mut(m).instance = NEXT.fetch_add(1, Ordering::Relaxed);
                }
                if snap.at.is_some() {
                    f.since = Some(Instant::now());
                }
            }
        }
        for (name, slot) in lock(&self.slots).iter() {
            let live = found
                .iter()
                .any(|f| &f.folder == name && f.active.as_ref().is_some_and(|m| !m.is_empty()));
            if !live {
                if let Some(mut p) = slot.proc.try_lock() {
                    *p = None;
                }
                *lock(&slot.health) = Health::default();
            }
        }
        *snap = Snapshot {
            at: Some(Instant::now()),
            found,
            enabled: enabled.grants,
        };
    }

    fn enabled_manifests(&self, queued: Option<Instant>) -> Vec<Arc<Manifest>> {
        self.refresh(false);
        let snap = lock(&self.snapshot);
        snap.found
            .iter()
            .filter(|f| !matches!((queued, f.since), (Some(at), Some(start)) if at < start))
            .filter_map(|f| f.active.clone())
            .collect()
    }

    /// Enabled, running-capable plugins that take `hook`.
    fn hooked(&self, hook: Hook, pack: &PackInfo, queued: Option<Instant>) -> Vec<Arc<Manifest>> {
        self.enabled_manifests(queued)
            .into_iter()
            .filter(|m| {
                m.takes(hook)
                    && m.inactive(&self.version, Some(pack)).is_none()
                    && !lock(&self.slot(&m.name).health).stopped
            })
            .collect()
    }

    fn live(&self, m: &Arc<Manifest>) -> bool {
        lock(&self.snapshot)
            .found
            .iter()
            .any(|f| f.active.as_ref().is_some_and(|live| Arc::ptr_eq(live, m)))
    }

    fn with_proc<T>(
        &self,
        m: &Arc<Manifest>,
        deadline: Instant,
        f: impl FnOnce(&mut Proc) -> Result<T, Fail>,
    ) -> Result<T, Fail> {
        let slot = self.slot(&m.name);
        let mut guard = slot.proc.try_lock_until(deadline).ok_or(Fail::Timeout)?;
        // The plugin could have been disabled or stopped while this request waited.
        // A timeout in the queue is not a process failure.
        if !self.live(m) {
            return Err(Fail::Off);
        }
        if lock(&slot.health).stopped {
            return Err(Fail::Stopped);
        }
        if Instant::now() >= deadline {
            return Err(Fail::Timeout);
        }
        let out = (|| {
            // A manifest edit can change both the handshake and the data scope.
            if guard
                .as_ref()
                .is_some_and(|p| !Arc::ptr_eq(p.manifest(), m))
            {
                *guard = None;
            }
            if guard.is_none() {
                drop(self.approval(m)?);
                let log = self
                    .logs
                    .as_ref()
                    .map(|d| d.join(format!("plugin-{}.log", m.name)));
                *guard = Some(Proc::start_until(
                    m,
                    &self.dir.join(&m.name),
                    log.as_deref(),
                    &self.version,
                    deadline,
                )?);
            }
            f(guard.as_mut().expect("started above"))
        })();
        let mut health = lock(&slot.health);
        match &out {
            // An oversized outbound context says nothing about process health.
            Err(Fail::Off) => *guard = None,
            Err(Fail::RequestTooLong) => {}
            Ok(_) => health.failures = 0,
            // The plugin answered, with an error of its own: it is alive.
            Err(Fail::Plugin(_)) => health.failures = 0,
            Err(e) => {
                *guard = None;
                health.failures += 1;
                health.last = Some(e.to_string());
                if health.failures >= FAILURES_MAX {
                    health.stopped = true;
                    health.last = Some(format!("stopped after repeated failures: {e}"));
                }
            }
        }
        out
    }

    fn request(
        &self,
        m: &Arc<Manifest>,
        method: &str,
        mut params: Value,
        deadline: Instant,
        context: &dyn Context,
    ) -> Result<Value, Fail> {
        let invocation = self.invocation(m, self.epoch(), method, &params, None);
        if !self.permitted(&invocation) {
            return Err(Fail::Off);
        }
        self.with_proc(m, deadline, |p| {
            // Serialise per plugin, with no database lock held during IPC.
            // Unknown or newer state must survive an old plugin's reply.
            let storage = m.state_version.zip(context.state());
            let previous = storage.and_then(|(version, store)| {
                store.read(&m.name).ok().filter(|old| {
                    old.is_null()
                        || old["version"]
                            .as_u64()
                            .is_some_and(|v| v <= u64::from(version))
                })
            });
            if let Some(old) = &previous {
                params["state"] = old.clone();
            }
            let deadline = deadline.min(Instant::now() + m.timeout);
            let id = {
                let _approval = self.approval(m)?;
                if !self.permitted(&invocation) || !context.live() {
                    return Err(Fail::Off);
                }
                p.begin_call(method, params, deadline)?
            };
            let outcome = self.callbacks(m, p, id, deadline, &invocation, Some(context));
            // Explicit refusals also carry plugin-authored text to the model.
            let _approval = self.approval(m)?;
            if !context.live() || !self.permitted(&invocation) {
                return Err(Fail::Off);
            }
            let reply = outcome?;
            if let (Some((version, store)), Some(old), Some(data)) =
                (storage, previous, reply.get("state"))
            {
                let valid = match method {
                    "prompt" => reply["lines"]
                        .as_array()
                        .is_some_and(|lines| lines.iter().all(Value::is_string)),
                    "tool_result" => reply.get("output").is_none_or(Value::is_string),
                    _ => reply["output"].is_string(),
                };
                // Recheck the exact approval before accepting a write in flight.
                if valid && store.replace(&m.name, &old, version, data).is_err() {
                    lock(&self.slot(&m.name).health).last =
                        Some("Plugin preference was not saved".into());
                }
            }
            Ok(reply)
        })
    }

    fn notify(
        &self,
        m: &Arc<Manifest>,
        method: &str,
        params: Value,
        epoch: u64,
        anchor: Option<plugin_api::Anchor>,
    ) {
        let call = self.invocation(m, epoch, method, &params, anchor);
        if !self.permitted(&call) {
            return;
        }
        let _ = self.with_proc(m, Instant::now() + START_TIMEOUT, |p| {
            let _approval = self.approval(m)?;
            if !self.permitted(&call) {
                return Err(Fail::Off);
            }
            p.notify(method, params)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_a_busy_plugin_spends_the_hook_budget_without_charging_a_failure() {
        let host = Host::new(PathBuf::new(), None, "test");
        let manifest =
            Manifest::parse("name = 'busy'\nprotocol = 1\ncommand = ['unused']", "busy").unwrap();
        let slot = host.inner.slot("busy");
        let _in_use = slot.proc.lock();
        let deadline = Instant::now() + Duration::from_millis(5);
        assert_eq!(
            host.inner
                .with_proc::<()>(&Arc::new(manifest), deadline, |_| unreachable!()),
            Err(Fail::Timeout)
        );
        assert_eq!(lock(&slot.health).failures, 0);
    }

    #[test]
    fn reenable_invalidates_work_already_selected_by_the_dispatcher() {
        let dir = std::env::temp_dir().join(format!("sermo-reactivate-{}", std::process::id()));
        let folder = dir.join("probe");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("plugin.toml"),
            "name = 'probe'\nprotocol = 1\ncommand = ['unused']\nhooks = ['message']",
        )
        .unwrap();
        let host = Host::new(dir.clone(), None, "test");
        host.set_enabled("probe", true).unwrap();
        let queued = Instant::now();
        let old = host
            .inner
            .hooked(Hook::Message, &PackInfo::default(), Some(queued))
            .pop()
            .unwrap();
        host.list(None);
        assert!(Arc::ptr_eq(&old, &host.inner.enabled_manifests(None)[0]));
        host.set_enabled("probe", false).unwrap();
        host.set_enabled("probe", true).unwrap();
        assert!(host.inner.enabled_manifests(Some(queued)).is_empty());
        assert_eq!(host.inner.enabled_manifests(None).len(), 1);
        assert_eq!(
            host.inner
                .with_proc::<()>(&old, Instant::now() + BUDGET, |_| unreachable!()),
            Err(Fail::Off)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_line_flattens_and_cuts() {
        assert_eq!(one_line("  a\nb\tc \u{7} ", 10), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc");
        assert_eq!(one_line("\n\n", 3), "");
    }

    #[test]
    fn tool_names() {
        assert!(Host::is_tool_name("dice__roll"));
        assert!(!Host::is_tool_name("search"));
        assert!(!Host::is_tool_name("__x"));
    }
}
