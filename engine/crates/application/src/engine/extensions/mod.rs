//! A child's identity and channel come exclusively from the dispatcher.
//! Never hold the runtime mutex while acquiring the database, invoking a
//! plugin, or awaiting a model. Closing a save invalidates all outstanding work.
mod cards;
mod query;
mod state;
mod story;

use super::*;
use plugin_api::{Broker, ExchangeResult, Invocation, Principal, Signal};
use serde_json::{Value, json};
use std::sync::{OnceLock, Weak, atomic::AtomicU64};
use std::time::{Duration, Instant};
use world::{channel, message, scene};

#[derive(Default)]
pub(super) struct Hub {
    epoch: AtomicU64,
    owner: OnceLock<Weak<Engine>>,
    run: Mutex<Run>,
}
type Identity = (String, u64);
#[derive(Default)]
struct Run {
    opened: bool,
    focus: Option<String>,
    focus_serial: u64,
    members: Vec<String>,
    minute: Option<i64>,
    cards: BTreeMap<String, cards::Entry>,
    timers: Vec<(Instant, Signal)>,
    pending: Vec<story::Job>,
    last: HashMap<String, (Instant, i64, String)>,
    session: HashMap<Identity, Value>,
}
impl Hub {
    fn run(&self) -> MutexGuard<'_, Run> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }
}
fn identity(p: &Principal) -> Identity {
    (p.plugin.clone(), p.revision)
}
fn field<'a>(args: &'a Value, name: &str, max: usize) -> Result<&'a str, &'static str> {
    args[name]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= max)
        .ok_or("invalid")
}
fn source(call: &Invocation) -> Result<world::ChannelId, &'static str> {
    call.channel
        .as_ref()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .map(world::ChannelId)
        .ok_or("no_channel")
}

impl Engine {
    pub fn start_plugins(self: &Arc<Self>) {
        if self.extensions.owner.set(Arc::downgrade(self)).is_err() {
            return;
        }
        self.signal("app.started", None, Value::Null, None);
        self.signal("corpus.opened", None, Value::Null, None);
        if let Ok(_lease) = self.active_save() {
            self.open_plugins()
        }
    }
    fn open_plugins(&self) {
        if !std::mem::replace(&mut self.extensions.run().opened, true) {
            self.signal("save.opened", None, Value::Null, None);
        }
    }
    pub(super) fn close_plugins(&self) {
        self.extensions.epoch.fetch_add(1, Ordering::AcqRel);
        let opened = {
            let mut run = self.extensions.run();
            let old = std::mem::take(&mut *run);
            // The front end's counter spans all saves in this process.
            run.focus_serial = old.focus_serial;
            old.opened
        };
        if opened {
            self.signal("save.closed", None, Value::Null, None);
        }
    }
    fn signal(
        &self,
        event: &'static str,
        channel: Option<String>,
        payload: Value,
        target: Option<Identity>,
    ) {
        self.anchored_signal(event, channel, payload, target, None)
    }
    fn anchored_signal(
        &self,
        event: &'static str,
        channel: Option<String>,
        payload: Value,
        target: Option<Identity>,
        anchor: Option<plugin_api::Anchor>,
    ) {
        if let Some(c) = &self.corpus {
            self.ports.plugins.publish(Signal {
                anchor,
                event,
                epoch: self.epoch(),
                channel,
                pack: c.plugin_pack.clone(),
                payload,
                target,
            });
        }
    }
    fn approved(&self, id: &Identity) -> bool {
        self.corpus
            .as_ref()
            .is_some_and(|c| self.ports.plugins.authorized(&id.0, id.1, &c.plugin_pack))
    }
    pub(super) fn changed_grants(&self, name: &str, on: bool) {
        let mut run = self.extensions.run();
        run.cards.retain(|_, e| e.owner.0 != name);
        run.session.retain(|(p, _), _| p != name);
        run.timers
            .retain(|(_, t)| t.target.as_ref().is_none_or(|p| p.0 != name));
        run.pending.retain(|j| j.owner.0 != name);
        let focus = run.focus.clone();
        drop(run);
        if on
            && let Some(c) = &self.corpus
            && let Some(rev) = self.ports.plugins.active_revision(name, &c.plugin_pack)
        {
            let id = (name.to_owned(), rev);
            self.signal("app.started", None, Value::Null, Some(id.clone()));
            self.signal("corpus.opened", None, Value::Null, Some(id.clone()));
            if let Ok(_lease) = self.active_save() {
                self.signal("save.opened", None, Value::Null, Some(id.clone()));
                if focus.is_some() {
                    self.signal("channel.opened", focus, Value::Null, Some(id))
                }
            }
        }
    }
    fn accessible(&self, call: &Invocation) -> bool {
        let Some(id) = &call.channel else { return true };
        let Ok(ch) = source(call) else { return false };
        let Ok(channel) = channel::get(&self.w(), ch) else {
            return false;
        };
        if let Some(anchor) = &call.anchor {
            let Ok(id) = anchor.id.parse() else {
                return false;
            };
            if !message::get(&self.w(), world::MessageId(id))
                .is_ok_and(|m| m.channel == ch && scene::fingerprint(&m) == anchor.fingerprint)
            {
                return false;
            }
        }
        channel.is_open()
            && channel
                .person()
                .is_none_or(|p| !world::bond::is_disabled(&self.w(), p).unwrap_or(true))
            && channel.kind != world::ChannelKind::Favorites
            && (self.extensions.run().focus.as_ref() == Some(id)
                || call.principal.allows("background:*")
                || channel
                    .person()
                    .is_some_and(|p| call.principal.allows(&format!("background:{}", p.as_str()))))
    }
}

impl Broker for Engine {
    fn epoch(&self) -> u64 {
        self.extensions.epoch.load(Ordering::Acquire)
    }
    fn permits(&self, call: &Invocation) -> bool {
        if call.epoch != self.epoch() {
            return false;
        }
        if matches!(
            call.event.as_str(),
            "app.started" | "corpus.opened" | "save.closed"
        ) {
            return call.channel.is_none();
        }
        let Ok(_lease) = self.active_save() else {
            return false;
        };
        self.epoch() == call.epoch && self.accessible(call)
    }
    fn exchange(&self, call: &Invocation, method: &str, args: &Value) -> ExchangeResult {
        if !args.is_object()
            || args.get("channel").is_some()
            || !self.permits(call)
            || call.event == "save.closed"
        {
            return Err("unavailable");
        }
        let p = &call.principal;
        let query = p.allows(&format!("query:{method}"));
        let action = p.allows(&format!("action:{method}"));
        let view = matches!(method, "view.show" | "view.clear")
            && p.allows(&format!("view:{}", field(args, "slot", 64)?));
        if !query && !action && !view {
            return Err("permission");
        }
        if query
            && matches!(
                method,
                "corpus.get_info"
                    | "corpus.catalog"
                    | "corpus.search"
                    | "people.get"
                    | "people.list"
            )
        {
            return self.public_query(call, method, args);
        }
        let _lease = self.active_save().map_err(|_| "no_save")?;
        if call.epoch != self.epoch() {
            return Err("closed");
        }
        match method {
            "plugin_state.get" | "plugin_state.set" => self.plugin_data(p, args, action),
            "view.show" | "view.clear" | "notification.show" | "presentation.play" => {
                self.show_card(call, method, args)
            }
            "event.schedule" | "event.trigger" => self.timer(call, method, args),
            "conversation.interject" | "conversation.request_turn" => {
                self.enqueue_story(call, method, args)
            }
            _ if query => self.save_query(call, method, args),
            _ => Err("unsupported"),
        }
    }
}

impl Engine {
    fn timer(&self, call: &Invocation, method: &str, args: &Value) -> ExchangeResult {
        if call.event == "timer.fired" || !call.principal.allows("event:timer.fired") {
            return Err("loop");
        }
        let ms = if method == "event.schedule" {
            args["delay_ms"]
                .as_u64()
                .filter(|d| (250..=86400000).contains(d))
                .ok_or("invalid")?
        } else {
            0
        };
        let name = field(args, "id", 64)?;
        let target = Some(identity(&call.principal));
        let pack = self
            .corpus()
            .map_err(|_| "unavailable")?
            .plugin_pack
            .clone();
        let mut run = self.extensions.run();
        run.timers
            .retain(|(_, t)| !(t.target == target && t.payload["id"] == name));
        if run.timers.len() >= 64
            || run
                .timers
                .iter()
                .filter(|(_, t)| t.target == target)
                .count()
                >= 8
        {
            return Err("limit");
        }
        run.timers.push((
            Instant::now() + Duration::from_millis(ms),
            Signal {
                event: "timer.fired",
                anchor: call.anchor.clone(),
                epoch: call.epoch,
                pack,
                channel: call.channel.clone(),
                payload: json!({"id":name}),
                target,
            },
        ));
        Ok(json!(true))
    }
}
