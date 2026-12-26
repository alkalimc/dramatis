use super::*;

#[derive(Clone)]
pub(super) struct Job {
    pub owner: Identity,
    call: Invocation,
    scene: scene::Scene,
    persona: Option<String>,
    queued: Instant,
}

impl Engine {
    pub(super) fn enqueue_story(
        &self,
        call: &Invocation,
        method: &str,
        args: &Value,
    ) -> ExchangeResult {
        let p = &call.principal;
        let model = method == "conversation.request_turn";
        let id = source(call)?;
        let actor = field(args, "actor", 128)?;
        let text = field(args, if model { "prompt" } else { "text" }, 4096)?;
        let (ch, msg) = {
            let w = self.w();
            let ch = channel::get(&w, id).map_err(|_| "no_channel")?;
            let m = if let Some(anchor) = &call.anchor {
                message::get(
                    &w,
                    world::MessageId(anchor.id.parse().map_err(|_| "missing")?),
                )
                .ok()
                .filter(|m| scene::fingerprint(m) == anchor.fingerprint)
            } else {
                message::last(&w, id).ok().flatten()
            }
            .filter(|m| m.channel == id && !m.text.is_empty())
            .ok_or("missing")?;
            (ch, m)
        };
        let (name, persona) = if let Some(g) = p.guests.iter().find(|a| a.id == actor) {
            (g.name.clone(), g.persona.clone())
        } else if model
            && let Some(person) = actor.strip_prefix("person:")
            && ch.persons().iter().any(|p| p.as_str() == person)
            && p.allows("query:channel.members")
            && !world::bond::is_disabled(&self.w(), &world::PersonId::from(person)).unwrap_or(true)
        {
            let c = self.corpus().map_err(|_| "unavailable")?;
            let a = c
                .persons()
                .iter()
                .find(|a| a.id == person)
                .ok_or("missing")?;
            let persona = c
                .with_folio(|f| f.prompt(person, "system"))
                .ok()
                .flatten()
                .ok_or("missing")?;
            (a.display.clone(), persona)
        } else {
            return Err("actor");
        };
        if model && (persona.trim().is_empty() || !self.has_chat()) {
            return Err("unavailable");
        }
        let mut selected = Vec::new();
        let visibility = match args
            .get("visibility")
            .map(|v| v.as_str().unwrap_or(""))
            .unwrap_or("user_only")
        {
            "presentation_only" if !model => {
                return self.show_card(
                    call,
                    "presentation.play",
                    &json!({"title":name,"text":text}),
                );
            }
            "user_only" => scene::Visibility::UserOnly,
            "channel" if p.allows("action:conversation.share") => scene::Visibility::Channel,
            "selected"
                if p.allows("action:conversation.share") && p.allows("query:channel.members") =>
            {
                let people = args["selected"]
                    .as_array()
                    .filter(|a| !a.is_empty() && a.len() <= 32)
                    .ok_or("invalid")?;
                for v in people {
                    let person = v
                        .as_str()
                        .filter(|s| ch.persons().iter().any(|id| id.as_str() == *s))
                        .ok_or("invalid")?;
                    selected.push(person.into());
                }
                scene::Visibility::Selected
            }
            _ => return Err("permission"),
        };
        let scene = scene::Scene {
            version: 1,
            channel: id.0,
            anchor: msg.id.0,
            plugin: p.plugin.clone(),
            actor: actor.into(),
            name,
            text: text.into(),
            visibility,
            selected,
            fingerprint: scene::fingerprint(&msg),
        };
        if scene::exists(&self.w(), &scene).map_err(|_| "unavailable")? {
            return Err("duplicate");
        }
        let mut run = self.extensions.run();
        if run.pending.len() >= 16
            || run.last.get(&p.plugin).is_some_and(|(t, anchor, event)| {
                t.elapsed() < Duration::from_secs(30)
                    || *anchor == msg.id.0
                    || *event == call.event_id
            })
        {
            return Err("limit");
        }
        run.last.insert(
            p.plugin.clone(),
            (Instant::now(), msg.id.0, call.event_id.clone()),
        );
        run.pending.push(Job {
            owner: identity(p),
            call: call.clone(),
            scene,
            persona: model.then_some(persona),
            queued: Instant::now(),
        });
        Ok(json!({"queued":true}))
    }

    fn live_job(&self, job: &Job) -> bool {
        if job.queued.elapsed() > Duration::from_secs(90)
            || !self.approved(&job.owner)
            || !self.permits(&job.call)
        {
            return false;
        }
        let Ok(_lease) = self.active_save() else {
            return false;
        };
        if job.call.epoch != self.epoch() {
            return false;
        }
        let s = &job.scene;
        let w = self.w();
        let Ok(ch) = channel::get(&w, world::ChannelId(s.channel)) else {
            return false;
        };
        if !ch.is_open() || scene::exists(&w, s).unwrap_or(true) {
            return false;
        }
        if let Some(id) = s.actor.strip_prefix("person:")
            && (!ch.persons().iter().any(|p| p.as_str() == id)
                || world::bond::is_disabled(&w, &world::PersonId::from(id)).unwrap_or(true))
        {
            return false;
        }
        s.selected
            .iter()
            .all(|id| ch.persons().iter().any(|p| p.as_str() == id))
            && message::get(&w, world::MessageId(s.anchor))
                .is_ok_and(|m| m.channel == ch.id && scene::fingerprint(&m) == s.fingerprint)
    }

    fn commit_story(&self, job: &Job) {
        let Ok(_lease) = self.active_save() else {
            return;
        };
        if self.live_job(job) {
            let _ = scene::insert(&self.w(), &job.scene);
        }
    }

    pub(super) fn flush_stories(&self) {
        if self.extensions.run().pending.is_empty() || !self.ports.agent.idle() {
            return;
        }
        let Some(mut job) = self.extensions.run().pending.pop() else {
            return;
        };
        let Some(persona) = job.persona.take() else {
            self.commit_story(&job);
            return;
        };
        let Some(engine) = self.extensions.owner.get().and_then(Weak::upgrade) else {
            return;
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            if !engine.live_job(&job) {
                return;
            }
            let weak = Arc::downgrade(&engine);
            let guard = Arc::new(job);
            let check = guard.clone();
            let valid = Box::new(move || weak.upgrade().is_some_and(|e| e.live_job(&check)));
            let id = ChannelId(guard.scene.channel.to_string());
            if let Ok(line) = engine
                .ports
                .agent
                .plugin_line(id, persona, guard.scene.text.clone(), valid)
                .await
                && !line.trim().is_empty()
                && line.len() <= 4096
            {
                let mut job = Arc::unwrap_or_clone(guard);
                job.scene.text = line;
                engine.commit_story(&job);
            }
        });
    }
}
