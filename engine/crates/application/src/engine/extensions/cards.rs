use super::*;

pub(super) struct Entry {
    pub owner: Identity,
    pub card: PluginCard,
    binding: Option<(world::ChannelId, world::MessageId, String)>,
    until: Option<Instant>,
    key: String,
}

fn image(raw: &str) -> bool {
    raw.len() <= 48 * 1024
        && raw.split_once(";base64,").is_some_and(|(mime, b)| {
            matches!(
                mime,
                "data:image/png" | "data:image/jpeg" | "data:image/gif" | "data:image/webp"
            ) && !b.is_empty()
                && b.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
        })
}
fn optional(args: &Value, k: &str, max: usize) -> Result<Option<String>, &'static str> {
    if args[k].is_null() {
        return Ok(None);
    }
    field(args, k, max).map(|s| Some(s.to_string()))
}

impl Engine {
    pub(super) fn show_card(
        &self,
        call: &Invocation,
        method: &str,
        args: &Value,
    ) -> ExchangeResult {
        let (slot, ttl) = match method {
            "notification.show" => ("notification", Some(6500)),
            "presentation.play" => (
                "chat.overlay",
                Some(
                    args["duration_ms"]
                        .as_u64()
                        .unwrap_or(3500)
                        .clamp(500, 15000),
                ),
            ),
            _ => (field(args, "slot", 64)?, None),
        };
        let key = optional(args, "id", 64)?.unwrap_or_else(|| "main".into());
        let ch = call.channel.clone();
        if slot.starts_with("chat.") && ch.is_none() {
            return Err("no_channel");
        }
        let anchor = if slot == "chat.message_attachment" {
            Some(
                optional(args, "anchor", 24)?
                    .or_else(|| call.anchor.as_ref().map(|a| a.id.clone()))
                    .ok_or("missing")?,
            )
        } else {
            None
        };
        let owner = identity(&call.principal);
        if method == "view.clear" {
            self.extensions.run().cards.retain(|_, e| {
                !(e.owner == owner
                    && e.card.channel == ch
                    && e.card.slot == slot
                    && e.card.anchor == anchor
                    && e.key == key
                    && e.until.is_none())
            });
            return Ok(json!(true));
        }
        let binding = if let Some(a) = &anchor {
            let id = world::MessageId(a.parse().map_err(|_| "invalid")?);
            let channel = source(call)?;
            let msg = message::get(&self.w(), id).map_err(|_| "missing")?;
            if msg.channel != channel || a != &id.to_string() {
                return Err("missing");
            }
            let fp = scene::fingerprint(&msg);
            if call
                .anchor
                .as_ref()
                .is_some_and(|v| v.id == *a && v.fingerprint != fp)
            {
                return Err("missing");
            }
            Some((channel, id, fp))
        } else {
            None
        };
        let id = serde_json::to_string(&(
            call.epoch,
            &owner,
            slot,
            &ch,
            &anchor,
            binding.as_ref().map(|v| &v.2),
            &key,
            method == "presentation.play",
        ))
        .map_err(|_| "invalid")?;
        let mut run = self.extensions.run();
        let card = PluginCard {
            id: id.clone(),
            plugin: owner.0.clone(),
            slot: slot.into(),
            channel: ch,
            anchor,
            title: optional(args, "title", 128)?.unwrap_or_default(),
            text: optional(args, "text", 4096)?.unwrap_or_default(),
            image: optional(args, "image", 49152)?,
            action: optional(args, "action", 96)?,
            visibility: None,
        };
        if card.image.as_deref().is_some_and(|s| !image(s))
            || (card.text.is_empty()
                && card.title.is_empty()
                && card.image.is_none()
                && card.action.is_none())
        {
            return Err("invalid");
        }
        if card.action.is_some() && !call.principal.allows("event:view.activated") {
            return Err("permission");
        }
        if !run.cards.contains_key(&id)
            && (run.cards.len() >= 64
                || run.cards.values().filter(|e| e.owner == owner).count() >= 12)
        {
            return Err("limit");
        }
        run.cards.insert(
            id,
            Entry {
                card,
                binding,
                owner,
                until: ttl.map(|n| Instant::now() + Duration::from_millis(n)),
                key,
            },
        );
        Ok(json!(true))
    }

    /// Check a snapshot without nesting plugin or database locks under Run.
    /// Keys include the approval generation and message fingerprint.
    fn reclaim(&self) {
        use std::collections::HashSet;
        let (owners, anchors) = {
            let run = self.extensions.run();
            let owners = run
                .session
                .keys()
                .chain(run.cards.values().map(|e| &e.owner))
                .chain(run.pending.iter().map(|j| &j.owner))
                .chain(run.timers.iter().filter_map(|(_, t)| t.target.as_ref()))
                .cloned()
                .collect::<HashSet<_>>();
            let anchors = run
                .cards
                .iter()
                .filter_map(|(k, e)| e.binding.as_ref().map(|b| (k.clone(), b.clone())))
                .collect::<Vec<_>>();
            (owners, anchors)
        };
        let stale = owners
            .into_iter()
            .filter(|(p, n)| !self.ports.plugins.loaded(p, *n))
            .collect::<HashSet<_>>();
        let removed = anchors
            .into_iter()
            .filter(|(_, (ch, id, fp))| {
                !message::get(&self.w(), *id)
                    .is_ok_and(|msg| msg.channel == *ch && scene::fingerprint(&msg) == *fp)
            })
            .map(|(k, _)| k)
            .collect::<HashSet<_>>();
        if stale.is_empty() && removed.is_empty() {
            return;
        }
        let mut run = self.extensions.run();
        run.cards
            .retain(|k, e| !removed.contains(k) && !stale.contains(&e.owner));
        run.session.retain(|k, _| !stale.contains(k));
        run.pending.retain(|j| !stale.contains(&j.owner));
        run.timers
            .retain(|(_, t)| t.target.as_ref().is_none_or(|p| !stale.contains(p)));
    }

    fn plugin_input(&self, input: PluginInput, focus: &Option<String>) -> ApiResult<()> {
        match input.kind.as_str() {
            "audio.started" | "audio.ended" => {
                let id = convert::world_message(&MessageId(input.id.clone()))?;
                let m = message::get(&self.w(), id).map_err(world_err)?;
                if Some(m.channel.to_string()) != *focus {
                    return Err(ApiError::NotFound);
                }
                let event = if input.kind == "audio.started" {
                    "audio.started"
                } else {
                    "audio.ended"
                };
                self.anchored_signal(
                    event,
                    focus.clone(),
                    json!({"id":input.id,"speaker":convert::author(&m.author)}),
                    None,
                    Some(plugin_api::Anchor {
                        id: m.id.to_string(),
                        fingerprint: scene::fingerprint(&m),
                    }),
                );
            }
            "view.activated" => {
                let (owner, channel, key, slot, anchor) = {
                    let run = self.extensions.run();
                    let e = run
                        .cards
                        .get(&input.id)
                        .filter(|e| {
                            e.card.action.is_some()
                                && e.until.is_none_or(|t| t > Instant::now())
                                && (e.card.channel.is_none() || &e.card.channel == focus)
                        })
                        .ok_or(ApiError::NotFound)?;
                    (
                        e.owner.clone(),
                        e.card.channel.clone(),
                        e.key.clone(),
                        e.card.slot.clone(),
                        e.binding.as_ref().map(|(_, id, fp)| plugin_api::Anchor {
                            id: id.to_string(),
                            fingerprint: fp.clone(),
                        }),
                    )
                };
                self.anchored_signal(
                    "view.activated",
                    channel,
                    json!({"id":key,"slot":slot}),
                    Some(owner),
                    anchor,
                )
            }
            _ => {
                return Err(ApiError::Invalid {
                    field: "plugin".into(),
                });
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn plugin_frame_impl(
        &self,
        channel: Option<ChannelId>,
        input: Option<PluginInput>,
    ) -> ApiResult<Vec<PluginCard>> {
        // Hiding a window revokes access even while selection is exclusively
        // locked by a switch that may ultimately fail.
        if let Some(i) = &input
            && i.kind == "focus.clear"
        {
            let serial = i.id.parse::<u64>().map_err(|_| ApiError::NotFound)?;
            let mut run = self.extensions.run();
            if serial > run.focus_serial {
                run.focus_serial = serial;
                run.focus = None;
                run.members.clear();
            }
            return Ok(Vec::new());
        }
        let _lease = self.active_save()?;
        // Focus is an ordered client transition, never a side effect of a
        // refresh, audio callback or click. Set it before any blocking reads.
        let mut input = input;
        let mut changed = false;
        if let Some(i) = &input
            && i.kind == "focus.set"
        {
            let serial = i.id.parse::<u64>().map_err(|_| ApiError::NotFound)?;
            let mut run = self.extensions.run();
            if serial <= run.focus_serial {
                return Ok(Vec::new());
            }
            run.focus_serial = serial;
            let focus = channel.as_ref().map(|id| id.0.clone());
            changed = focus != run.focus;
            run.focus = focus;
            input = None;
        }
        if let Some(i) = &input
            && i.kind == "state.clear"
        {
            self.clear_plugin_data(&i.id)?;
            return Ok(Vec::new());
        }
        self.open_plugins();
        self.reclaim();
        let ch = channel.as_ref().map(convert::world_channel).transpose()?;
        let members = if let Some(id) = ch {
            channel::get(&self.w(), id)
                .map_err(world_err)?
                .participants
                .iter()
                .map(|p| p.as_str().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let focus = channel.map(|id| id.0);
        let minute = self.now().ms / 60000;
        let now = Instant::now();
        let (membership, time, timers, entries) = {
            let mut run = self.extensions.run();
            if run.focus != focus {
                return Err(ApiError::NotFound);
            }
            let membership = run.members != members;
            run.members = members;
            let time = run.minute.replace(minute) != Some(minute);
            let timers = run
                .timers
                .extract_if(.., |(due, _)| *due <= now)
                .collect::<Vec<_>>();
            run.cards.retain(|_, e| e.until.is_none_or(|u| u > now));
            let entries = run
                .cards
                .values()
                .filter(|e| e.card.channel.is_none() || e.card.channel == focus)
                .map(|e| (e.owner.clone(), e.card.clone()))
                .collect::<Vec<_>>();
            (membership, time, timers, entries)
        };
        if changed && focus.is_some() {
            self.signal("channel.opened", focus.clone(), Value::Null, None)
        } else if membership && focus.is_some() {
            self.signal("channel.members_changed", focus.clone(), Value::Null, None)
        }
        if time {
            self.signal(
                "world.time_changed",
                None,
                json!({"ms":self.now().ms}),
                None,
            )
        }
        if let Some(input) = input {
            self.plugin_input(input, &focus)?
        }
        for (_, t) in timers {
            self.ports.plugins.publish(t)
        }
        self.flush_stories();
        let mut accepted = HashMap::new();
        let mut cards = entries
            .into_iter()
            .filter(|(p, _)| {
                *accepted
                    .entry(p.clone())
                    .or_insert_with(|| self.approved(p))
            })
            .map(|(_, c)| c)
            .collect::<Vec<_>>();
        if let Some(id) = ch {
            cards.extend(
                scene::recent(&self.w(), id, 64)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| PluginCard {
                        id: format!("scene.{}.{}.{}", s.channel, s.anchor, s.plugin),
                        plugin: s.plugin,
                        slot: "chat.message_attachment".into(),
                        channel: focus.clone(),
                        anchor: Some(s.anchor.to_string()),
                        title: s.name,
                        text: s.text,
                        image: None,
                        action: None,
                        visibility: Some(
                            match s.visibility {
                                scene::Visibility::UserOnly => "user_only",
                                scene::Visibility::Channel => "channel",
                                scene::Visibility::Selected => "selected",
                            }
                            .into(),
                        ),
                    }),
            );
        }
        Ok(cards)
    }
}
