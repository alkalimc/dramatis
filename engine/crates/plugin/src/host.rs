//! The plugin host: discovery, the enabled list, process supervision and the hooks.
//!
//! Every call into a plugin is blocking, bounded by a timeout and isolated: a failure of
//! any kind is returned to the caller as "no contribution", never as an error that could
//! stop a turn. A plugin that fails [`FAILURES_MAX`] times in a row is stopped until the
//! user turns it off and on again.
//!
//! Callers on an async executor reach these through a worker thread (the agent's
//! `plugins` module); nothing here waits on a lock for longer than one call.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use plugin_api::{Context, Hooks, Notification, PackInfo, Settings, ToolError};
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
    manifest: Result<Arc<Manifest>, String>,
}

#[derive(Default)]
struct Snapshot {
    at: Option<Instant>,
    found: Vec<Found>,
    enabled: BTreeSet<String>,
}

struct Inner {
    dir: PathBuf,
    logs: Option<PathBuf>,
    version: String,
    settings: Mutex<()>,
    snapshot: Mutex<Snapshot>,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

/// The plugins of one home. Cheap to share behind an `Arc`.
pub struct Host {
    inner: Arc<Inner>,
    events: OnceLock<crate::queue::Sender<(Instant, Notification)>>,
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
        Self {
            inner: Arc::new(Inner {
                dir,
                logs,
                version: version.to_owned(),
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
                let enabled = snap.enabled.contains(&f.folder);
                let status = lock(&self.inner.slot(&f.folder).health).last.clone();
                match &f.manifest {
                    Ok(m) => Listing {
                        name: f.folder.clone(),
                        version: m.version.clone(),
                        description: m.description.clone(),
                        hooks: m.hooks.iter().map(|h| h.name().to_owned()).collect(),
                        tools: m.tools.iter().map(|t| m.full_name(t)).collect(),
                        enabled,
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
                        problem: Some(e.clone()),
                        status: None,
                    },
                }
            })
            .collect()
    }

    /// Turn a plugin on or off. Turning it off ends its process; turning it on clears
    /// any earlier failures.
    pub fn set_enabled(&self, name: &str, on: bool) -> Result<(), Error> {
        // Serialize the whole read-modify-write, including the shared temporary file.
        let _settings = lock(&self.inner.settings);
        self.inner.refresh(true);
        let mut enabled = {
            let snap = lock(&self.inner.snapshot);
            match snap.found.iter().find(|f| f.folder == name) {
                None => return Err(Error::Unknown(name.into())),
                Some(Found {
                    manifest: Err(e), ..
                }) if on => return Err(Error::Invalid(e.clone())),
                Some(_) => {}
            }
            snap.enabled.clone()
        };
        if on {
            enabled.insert(name.to_owned());
        } else {
            enabled.remove(name);
        }
        self.inner.write_enabled(&enabled)?;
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
            .filter(|m| m.inactive(&self.inner.version, Some(pack)).is_none())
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
                "context":context.fields(m.extension.as_deref())});
            let Ok(reply) = self.inner.request(&m, "prompt", params, deadline) else {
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
            let context = context.fields(m.extension.as_deref());
            let params = json!({
                "tool": tool,
                "arguments": arguments,
                "output": clip(&output, OUTPUT_CHARS),
                "context": context,
            });
            if let Ok(reply) = self.inner.request(&m, "tool_result", params, deadline)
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
        let context = context.fields(m.extension.as_deref());
        let arguments = serde_json::from_str::<Value>(arguments)
            .map_err(|e| Fail::BadReply(format!("arguments: {e}")))?;
        if !arguments.is_object() {
            return Err(Fail::BadReply("expected an arguments object".into()));
        }
        let params = json!({"tool": tool, "arguments": arguments, "context": context});
        let deadline = Instant::now() + START_TIMEOUT + m.timeout;
        let reply = self.inner.request(&m, "tool", params, deadline)?;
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
        let tx = self.events.get_or_init(|| {
            let (tx, rx) = crate::queue::bounded::<(Instant, Notification)>(EVENTS_QUEUE);
            let inner = self.inner.clone();
            // One FIFO keeps deltas before the final message and the end of the turn.
            let _ = thread::Builder::new()
                .name("sermo-plugin-events".into())
                .spawn(move || {
                    for (at, event) in rx {
                        let hook = event.hook;
                        for m in inner.hooked(hook, event.context.pack(), Some(at)) {
                            let mut params = event.params.clone();
                            if let Some(fields) = params.as_object_mut() {
                                fields.insert(
                                    "context".into(),
                                    event.context.fields(m.extension.as_deref()),
                                );
                                inner.notify(&m, hook.name(), params);
                            }
                        }
                    }
                });
            tx
        });
        let _ = tx.send((Instant::now(), event), hook == Hook::MessageDelta);
    }
}

impl Settings for Host {
    fn list(&self, pack: Option<&PackInfo>) -> Vec<Listing> {
        Host::list(self, pack)
    }

    fn set_enabled(&self, name: &str, on: bool) -> Result<(), Error> {
        Host::set_enabled(self, name, on)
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
                snap.enabled.contains(&f.folder) && f.manifest.as_ref().is_ok_and(|m| m.takes(hook))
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

    fn read_enabled(&self) -> BTreeSet<String> {
        std::fs::read_to_string(self.dir.join(ENABLED_FILE))
            .ok()
            .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
            .and_then(|t| {
                t.get("enabled")?.as_array().map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .unwrap_or_default()
    }

    fn write_enabled(&self, enabled: &BTreeSet<String>) -> Result<(), Error> {
        let io = |e: std::io::Error| Error::Io(e.to_string());
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        let list: Vec<&str> = enabled.iter().map(String::as_str).collect();
        let text = format!(
            "enabled = {}\n",
            serde_json::to_string(&list).expect("names serialise")
        );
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
                    manifest: Manifest::load(&path).map(Arc::new),
                });
            }
        }
        found.sort_by(|a, b| a.folder.cmp(&b.folder));
        let enabled = self.read_enabled();
        if snap.at.is_some() {
            for f in &mut found {
                f.since = match snap.found.iter().find(|prev| prev.folder == f.folder) {
                    Some(prev)
                        if snap.enabled.contains(&f.folder) && prev.manifest == f.manifest =>
                    {
                        // Preserve identity only through uninterrupted use of this manifest.
                        f.manifest = prev.manifest.clone();
                        prev.since
                    }
                    _ => Some(Instant::now()),
                };
            }
        }
        for (name, slot) in lock(&self.slots).iter() {
            let live = enabled.contains(name)
                && found
                    .iter()
                    .any(|f| &f.folder == name && f.manifest.is_ok());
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
            enabled,
        };
    }

    fn enabled_manifests(&self, queued: Option<Instant>) -> Vec<Arc<Manifest>> {
        self.refresh(false);
        let snap = lock(&self.snapshot);
        snap.found
            .iter()
            .filter(|f| snap.enabled.contains(&f.folder))
            .filter(|f| !matches!((queued, f.since), (Some(at), Some(start)) if at < start))
            .filter_map(|f| f.manifest.as_ref().ok().cloned())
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
        {
            let snap = lock(&self.snapshot);
            if !snap.enabled.contains(&m.name)
                || !snap
                    .found
                    .iter()
                    .any(|f| f.manifest.as_ref().is_ok_and(|live| Arc::ptr_eq(live, m)))
            {
                return Err(Fail::Off);
            }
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
        params: Value,
        deadline: Instant,
    ) -> Result<Value, Fail> {
        self.with_proc(m, deadline, |p| {
            p.call_until(method, params, deadline.min(Instant::now() + m.timeout))
        })
    }

    fn notify(&self, m: &Arc<Manifest>, method: &str, params: Value) {
        let _ = self.with_proc(m, Instant::now() + START_TIMEOUT, |p| {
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
                .request(&Arc::new(manifest), "prompt", json!({}), deadline),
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
                .request(&old, "prompt", json!({}), Instant::now() + BUDGET),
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
