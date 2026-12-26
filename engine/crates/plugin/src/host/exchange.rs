//! A bounded callback window under an approved request. Never read unsolicited
//! commands from stdout. The host supplies identity, channel and save generation.
use super::*;

pub(super) enum Delivery {
    Agent(u64, Notification),
    App(Signal),
}

fn signal_name(hook: Hook) -> &'static str {
    match hook {
        Hook::Message => "message.committed",
        Hook::MessageDelta => "message.delta",
        Hook::Turn => "turn.completed",
        Hook::History => "message.changed",
        Hook::Prompt | Hook::ToolResult => "",
    }
}

impl Manifest {
    pub(super) fn reacts(&self, hook: Hook) -> bool {
        self.permissions
            .events
            .iter()
            .any(|k| k == signal_name(hook))
    }
}

impl Host {
    pub fn attach(&self, services: Weak<dyn Broker>) {
        let _ = self.inner.broker.set(services);
    }

    pub(super) fn enqueue(&self, item: Delivery, delta: bool) {
        let tx = self.events.get_or_init(|| {
            let (tx, rx) = crate::queue::bounded::<(Instant, Delivery)>(EVENTS_QUEUE);
            let inner = self.inner.clone();
            let _ = thread::Builder::new()
                .name("sermo-plugin-events".into())
                .spawn(move || {
                    for (at, item) in rx {
                        match item {
                            Delivery::Agent(epoch, event) if epoch == inner.epoch() => {
                                let hook = event.hook;
                                for m in inner.hooked(hook, event.context.pack(), Some(at)) {
                                    let mut params = event.params.clone();
                                    if let Some(fields) = params.as_object_mut() {
                                        fields.insert(
                                            "context".into(),
                                            m.context(event.context.as_ref()),
                                        );
                                        inner.notify(
                                            &m,
                                            hook.name(),
                                            params,
                                            epoch,
                                            event.context.anchor(),
                                        );
                                    }
                                }
                                if hook == Hook::Turn
                                    && !matches!(
                                        event.params["state"]["kind"].as_str(),
                                        Some("done" | "failed")
                                    )
                                {
                                    continue;
                                }
                                let signal = Signal {
                                    epoch,
                                    event: signal_name(hook),
                                    anchor: event.context.anchor(),
                                    channel: None,
                                    pack: event.context.pack().clone(),
                                    payload: event.params,
                                    target: None,
                                };
                                inner.deliver(at, signal, Some(event.context.as_ref()));
                            }
                            Delivery::App(signal) => inner.deliver(at, signal, None),
                            _ => {}
                        }
                    }
                });
            tx
        });
        let _ = tx.send((Instant::now(), item), delta);
    }
}

impl Inner {
    fn broker(&self) -> Option<Arc<dyn Broker>> {
        self.broker.get()?.upgrade()
    }
    pub(super) fn permitted(&self, call: &Invocation) -> bool {
        self.broker
            .get()
            .is_none_or(|w| w.upgrade().is_some_and(|b| b.permits(call)))
    }

    pub(super) fn epoch(&self) -> u64 {
        self.broker().map_or(0, |b| b.epoch())
    }

    pub(super) fn invocation(
        &self,
        m: &Manifest,
        epoch: u64,
        event: &str,
        params: &Value,
        anchor: Option<plugin_api::Anchor>,
    ) -> Invocation {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Invocation {
            principal: m.principal(),
            epoch,
            event: event.into(),
            event_id: format!("{}-{}", epoch, NEXT.fetch_add(1, Ordering::Relaxed)),
            anchor,
            channel: params["context"]["channel"]["id"]
                .as_str()
                .map(String::from),
        }
    }

    fn deliver(&self, at: Instant, s: Signal, context: Option<&dyn Context>) {
        let Some(broker) = self.broker() else { return };
        let budget = at + BUDGET;
        for m in self.enabled_manifests(Some(at)) {
            if Instant::now() >= budget {
                break;
            }
            if !m.permissions.events.iter().any(|e| e == s.event)
                || s.target
                    .as_ref()
                    .is_some_and(|(name, rev)| &m.name != name || m.instance != *rev)
                || m.inactive(&self.version, Some(&s.pack)).is_some()
            {
                continue;
            }
            let fields = context.map(|c| m.context(c)).unwrap_or_else(|| {
                json!({
                    "channel":s.channel.as_ref().map(|id|json!({"id":id})),
                    "pack":{"name":s.pack.name,"version":s.pack.version}
                })
            });
            let mut params = json!({"event":s.event,"payload":s.payload,"context":fields,
                "origin": if s.target.is_some() {"interaction"} else {"host"}});
            let call = self.invocation(&m, s.epoch, s.event, &params, s.anchor.clone());
            if !broker.permits(&call) {
                continue;
            }
            params["event_id"] = json!(call.event_id);
            let generation = if s.event == "save.closed" {
                s.epoch.wrapping_sub(1)
            } else {
                s.epoch
            };
            params["generation"] = json!(generation.to_string());
            let _ = self.with_proc(&m, budget, |p| {
                let deadline = budget.min(Instant::now() + m.timeout);
                let id = {
                    let _guard = self.approval(&m)?;
                    if !broker.permits(&call) {
                        return Err(Fail::Off);
                    }
                    p.begin_call("event", params, deadline)?
                };
                self.callbacks(&m, p, id, deadline, &call, None)
            });
        }
    }

    // Cold index queries may wait on an unrelated search. Bound the work
    // and drop late results without holding a permission lock during I/O.
    fn read_query(
        broker: Arc<dyn Broker>,
        call: &Invocation,
        method: &str,
        args: &Value,
        deadline: Instant,
    ) -> Result<plugin_api::ExchangeResult, Fail> {
        static BUSY: AtomicU64 = AtomicU64::new(0);
        struct Ticket;
        impl Drop for Ticket {
            fn drop(&mut self) {
                BUSY.fetch_sub(1, Ordering::Release);
            }
        }
        let count = BUSY.fetch_add(1, Ordering::AcqRel);
        let ticket = Ticket;
        if count >= 2 {
            return Ok(Err("busy"));
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (call, method, args) = (call.clone(), method.to_owned(), args.clone());
        thread::Builder::new()
            .name("sermo-plugin-read".into())
            .spawn(move || {
                let _ticket = ticket;
                if Instant::now() < deadline {
                    let _ = tx.send(broker.exchange(&call, &method, &args));
                }
            })
            .map_err(|e| Fail::Spawn(e.to_string()))?;
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| Fail::Timeout)
    }

    pub(super) fn callbacks(
        &self,
        m: &Arc<Manifest>,
        p: &mut Proc,
        id: u64,
        deadline: Instant,
        call: &Invocation,
        context: Option<&dyn Context>,
    ) -> Result<Value, Fail> {
        p.exchange(id, deadline, |p, method, args| {
            let mut guard = self.approval(m)?;
            if context.is_some_and(|c| !c.live()) || Instant::now() >= deadline {
                return Err(Fail::Off);
            }
            let broker = self.broker().ok_or(Fail::Off)?;
            if !broker.permits(call) {
                return Err(Fail::Off);
            }
            let result = if call.event == "save.closed" {
                Err("closed")
            } else if matches!(method, "corpus.search" | "corpus.catalog") {
                drop(guard);
                let result = Self::read_query(broker.clone(), call, method, args, deadline)?;
                guard = self.approval(m)?;
                result
            } else {
                broker.exchange(call, method, args)
            };
            let _guard = guard;
            if Instant::now() >= deadline
                || context.is_some_and(|c| !c.live())
                || !broker.permits(call)
            {
                return Err(Fail::Off);
            }
            let result = match result {
                Ok(value) => json!({"id":id,"return":value}),
                Err(reason) => json!({"id":id,"denied":reason}),
            };
            match p.send(&result, false) {
                Err(Fail::RequestTooLong) => p.send(&json!({"id":id,"denied":"too_large"}), false),
                other => other,
            }
        })
    }
}
