//! Channels, history, groups, the commands that start a model turn, and read-aloud.

use world::{channel, message, settings};

use super::{ActiveSave, Engine, io};
use api::cites;
use api::error::{ApiError, ApiResult};
use api::events::WorldChange;
use api::types::*;
use api::views::*;
use projection::convert::{self, world_err, world_person};
use projection::meta::{MessageMeta, actions};

/// The most messages one `history` call returns.
const HISTORY_MAX: u32 = 500;
/// Most messages one search across the conversations returns.
const SEARCH_MAX: u32 = 100;

/// `text` as it is read aloud: scene lines (whole lines, as the screen sets them apart)
/// and citation marks are not speech.
fn spoken(text: &str, open: &str, close: &str) -> String {
    let speech: Vec<&str> = text
        .lines()
        .filter(|l| cites::scene_inner(l, open, close).is_none())
        .collect();
    cites::strip(&speech.join("\n"))
}

impl Engine {
    /// Channels with something in them, and the host's own; a direct channel opened and
    /// never written to is not a conversation yet.
    pub(crate) fn channels_impl(&self) -> ApiResult<Vec<ChannelSummary>> {
        // Opening Favorites is a write. The picker needs only an empty list.
        let _save = match self.active_save() {
            Ok(save) => save,
            Err(ApiError::Locked | ApiError::NotFound) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let offset = self.now().offset_min;
        let channels = {
            let w = self.w();
            channel::favorites(&w).map_err(world_err)?;
            channel::summaries(&w).map_err(world_err)?
        };
        // Resolving names and upload paths needs no world lock.
        let mut out = Vec::with_capacity(channels.len());
        for channel::Summary {
            channel: ch,
            last_at,
            mode,
            unread,
        } in channels
        {
            let host = ch.is_host_channel();
            if last_at.is_none() && !host && !ch.is_favorites() {
                continue;
            }
            out.push(ChannelSummary {
                id: convert::channel_id(ch.id),
                kind: match (host, ch.kind) {
                    (true, _) => ChannelKind::Host,
                    (_, world::ChannelKind::Direct) => ChannelKind::Direct,
                    (_, world::ChannelKind::Group) => ChannelKind::Group,
                    (_, world::ChannelKind::Favorites) => ChannelKind::Favorites,
                },
                origin: convert::origin(ch.origin),
                participants: ch
                    .participants
                    .iter()
                    .filter_map(world::Actor::person)
                    .map(|p| self.person_ref(p.as_str()))
                    .chain(ch.has(&world::Actor::Host).then(|| PersonRef {
                        id: PersonId::from(HOST_MEMBER),
                        name: self.host_name(),
                        pronoun: None,
                    }))
                    .collect(),
                topic: ch.topic,
                name: ch.name,
                avatar: self.upload_file(ch.avatar.as_deref()),
                archived: ch.archived,
                mode: convert::mode(mode),
                last_at: last_at.map(|at| convert::ts(at, offset)),
                unread,
            });
        }
        Ok(out)
    }

    pub(crate) fn history_impl(
        &self,
        ch: &ChannelId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> ApiResult<Vec<Message>> {
        let ch = convert::world_channel(ch)?;
        let before = before.map(convert::world_message).transpose()?;
        let offset = self.now().offset_min;
        let w = self.w();
        channel::get(&w, ch).map_err(world_err)?;
        let rows =
            message::history(&w, ch, before, limit.clamp(1, HISTORY_MAX)).map_err(world_err)?;
        Ok(rows
            .iter()
            .map(|m| convert::message(&w, m, offset))
            .collect())
    }

    pub(crate) fn search_messages_impl(&self, query: &str) -> ApiResult<Vec<Message>> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        let offset = self.now().offset_min;
        let w = self.w();
        let rows = message::search_where(&w, &terms, SEARCH_MAX, |m| {
            !MessageMeta::of(m.attachment.as_ref()).service
        })
        .map_err(world_err)?;
        Ok(rows
            .iter()
            .map(|m| convert::message(&w, m, offset))
            .collect())
    }
}

impl ActiveSave<'_> {
    pub(crate) fn open_direct_impl(&self, person: &PersonId) -> ApiResult<ChannelId> {
        self.require_available(person)?;
        let id = channel::direct(&self.w(), &world_person(person)).map_err(world_err)?;
        Ok(convert::channel_id(id))
    }

    pub(crate) fn host_channel_impl(&self) -> ApiResult<ChannelId> {
        let id = channel::host(&self.w()).map_err(world_err)?;
        Ok(convert::channel_id(id))
    }

    pub(crate) async fn send_message_impl(
        &self,
        ch: ChannelId,
        text: String,
        image: Option<ImagePart>,
        reply_to: Option<MessageId>,
    ) -> ApiResult<MessageId> {
        if text.trim().is_empty() && image.is_none() {
            return Err(ApiError::Invalid {
                field: "text".into(),
            });
        }
        let id = convert::world_channel(&ch)?;
        let found = channel::get(&self.w(), id).map_err(world_err)?;
        if !found.is_open() {
            return Err(ApiError::Invalid {
                field: "channel".into(),
            });
        }
        if let Some(r) = &reply_to {
            let quoted = message::get(&self.w(), convert::world_message(r)?).map_err(world_err)?;
            if quoted.channel != id {
                return Err(ApiError::Invalid {
                    field: "reply_to".into(),
                });
            }
        }
        if let Some(p) = found.person() {
            self.require_available(&PersonId(p.0.clone()))?;
        }
        // A note in the favorites goes to no model.
        if !self.has_chat() && !found.is_favorites() {
            return Err(ApiError::NoEndpoint);
        }
        self.ports
            .agent
            .send_message(ch, text, image, reply_to)
            .await
    }

    pub(crate) async fn wrapup_impl(&self, ch: ChannelId) -> ApiResult<()> {
        channel::get(&self.w(), convert::world_channel(&ch)?).map_err(world_err)?;
        if !self.has_chat() {
            return Err(ApiError::NoEndpoint);
        }
        self.ports.agent.wrapup(ch).await
    }

    pub(crate) async fn rewind_impl(&self, ch: ChannelId, message: MessageId) -> ApiResult<String> {
        channel::get(&self.w(), convert::world_channel(&ch)?).map_err(world_err)?;
        self.ports.agent.rewind(ch, message).await
    }

    pub(crate) async fn delete_message_impl(
        &self,
        ch: ChannelId,
        message: MessageId,
    ) -> ApiResult<()> {
        channel::get(&self.w(), convert::world_channel(&ch)?).map_err(world_err)?;
        self.ports.agent.delete_message(ch, message).await
    }

    pub(crate) async fn regenerate_impl(&self, ch: ChannelId, message: MessageId) -> ApiResult<()> {
        channel::get(&self.w(), convert::world_channel(&ch)?).map_err(world_err)?;
        if !self.has_chat() {
            return Err(ApiError::NoEndpoint);
        }
        self.ports.agent.regenerate(ch, message).await
    }

    pub(crate) async fn forward_impl(&self, msg: MessageId, to: ForwardTo) -> ApiResult<ChannelId> {
        let stored = message::get(&self.w(), convert::world_message(&msg)?).map_err(world_err)?;
        let meta = MessageMeta::of(stored.attachment.as_ref());
        let has_picture = meta.picture.is_some();
        // A context line of the harness is no one's words.
        if meta.service || (stored.text.trim().is_empty() && !has_picture) {
            return Err(ApiError::Invalid {
                field: "message".into(),
            });
        }
        match &to {
            ForwardTo::Person { id } => {
                self.require_available(id)?;
                if !self.has_chat() {
                    return Err(ApiError::NoEndpoint);
                }
            }
            ForwardTo::Host if !self.has_chat() => return Err(ApiError::NoEndpoint),
            ForwardTo::Host | ForwardTo::Favorites => {}
        }
        self.ports.agent.forward(msg, to).await
    }

    pub(crate) fn favorites_channel_impl(&self) -> ApiResult<ChannelId> {
        let id = channel::favorites(&self.w()).map_err(world_err)?;
        Ok(convert::channel_id(id))
    }

    pub(crate) fn delete_saved_impl(&self, msg: &MessageId) -> ApiResult<()> {
        message::delete_saved(&self.w(), convert::world_message(msg)?).map_err(world_err)
    }

    pub(crate) fn mark_read_impl(&self, ch: &ChannelId, up_to: &MessageId) -> ApiResult<()> {
        channel::mark_read(
            &self.w(),
            convert::world_channel(ch)?,
            convert::world_message(up_to)?,
        )
        .map_err(world_err)
    }

    pub(crate) fn create_group_impl(
        &self,
        members: Vec<PersonId>,
        topic: Option<String>,
    ) -> ApiResult<ChannelId> {
        let mut unique: Vec<PersonId> = Vec::new();
        for m in members {
            if !unique.contains(&m) {
                unique.push(m);
            }
        }
        if unique.is_empty() {
            return Err(ApiError::Invalid {
                field: "members".into(),
            });
        }
        for m in &unique {
            self.require_available(m)?;
        }
        let members: Vec<world::PersonId> = unique.iter().map(world_person).collect();
        let topic = topic.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        let id = channel::create_group(&self.w(), &members, topic.as_deref(), world::Origin::User)
            .map_err(world_err)?;
        let id = convert::channel_id(id);
        self.changed(vec![WorldChange::Channel { id: id.clone() }]);
        Ok(id)
    }

    /// Who wrote a suggestion: a person, or the host (`None`).
    fn proposer(author: &world::Actor) -> Option<PersonId> {
        author.person().map(|p| PersonId(p.0.clone()))
    }

    pub(crate) async fn open_found_impl(
        &self,
        msg: &MessageId,
        action: u32,
        person: &PersonId,
    ) -> ApiResult<ChannelId> {
        let invalid = || ApiError::Invalid {
            field: "action".into(),
        };
        let stored = message::get(&self.w(), convert::world_message(msg)?).map_err(world_err)?;
        let Some((_, ToolAction::FindPeople { topic, persons })) =
            actions(stored.tool_calls.as_ref()).nth(action as usize)
        else {
            return Err(invalid());
        };
        if !persons.iter().any(|p| p.id == *person) {
            return Err(invalid());
        }
        let ch = self.open_direct_impl(person)?;
        self.ports
            .agent
            .found_opened(ch.clone(), Self::proposer(&stored.author), topic)
            .await?;
        Ok(ch)
    }

    pub(crate) async fn open_offer_impl(
        &self,
        msg: &MessageId,
        action: u32,
    ) -> ApiResult<ChannelId> {
        let (group, opening) = self.group_from_offer(msg, action)?;
        if let Some((by, purpose)) = opening {
            self.ports
                .agent
                .group_opened(group.clone(), by, purpose)
                .await?;
        }
        self.changed(vec![WorldChange::Channel { id: group.clone() }]);
        Ok(group)
    }

    /// The group an offer stands for, made if it was not yet. A group made now with a
    /// purpose also returns who suggested it and the purpose, for its first line.
    #[allow(clippy::type_complexity)]
    fn group_from_offer(
        &self,
        msg: &MessageId,
        action: u32,
    ) -> ApiResult<(ChannelId, Option<(Option<PersonId>, String)>)> {
        let invalid = || ApiError::Invalid {
            field: "action".into(),
        };
        let mid = convert::world_message(msg)?;
        let stored = message::get(&self.w(), mid).map_err(world_err)?;
        let (
            _,
            ToolAction::CreateGroup {
                members, purpose, ..
            },
        ) = actions(stored.tool_calls.as_ref())
            .nth(action as usize)
            .ok_or_else(invalid)?
        else {
            return Err(invalid());
        };
        for person in &members {
            self.require_available(&person.id)?;
        }
        let ids: Vec<_> = members.iter().map(|m| world_person(&m.id)).collect();
        // A second client can act between availability checks and acquiring
        // the writer. Resolve the index again against the latest complete JSON.
        world::atomic(&self.w(), |w| {
            let current = message::get(w, mid)?;
            let changed = || world::Error::Invalid("group offer changed".into());
            let mut raw = current.tool_calls.ok_or_else(changed)?;
            let (
                offset,
                ToolAction::CreateGroup {
                    members: latest,
                    purpose: topic,
                    channel: existing,
                },
            ) = actions(Some(&raw))
                .nth(action as usize)
                .ok_or_else(changed)?
            else {
                return Err(changed());
            };
            if latest != members
                || purpose != topic
                || current.author != stored.author
                || current.channel != stored.channel
                || current.at != stored.at
            {
                return Err(changed());
            }
            if let Some(c) = existing {
                let id = convert::world_channel(&c).map_err(|_| changed())?;
                match channel::get(w, id) {
                    Ok(group)
                        if group.deleted_at.is_none()
                            && group.kind == world::ChannelKind::Group =>
                    {
                        return Ok((c, None));
                    }
                    Ok(_) | Err(world::Error::NotFound { .. }) => (),
                    Err(e) => return Err(e),
                }
            }
            for person in &ids {
                world::bond::ensure_available(w, person)?;
            }
            let (group, opening) =
                if let Some(same) = channel::find_group_with(w, &ids, purpose.as_deref())? {
                    (same.id, None)
                } else {
                    let created = channel::create_proposed_group(
                        w,
                        &ids,
                        purpose.as_deref(),
                        world::Origin::User,
                    )?;
                    (
                        created,
                        purpose.map(|p| (Self::proposer(&current.author), p)),
                    )
                };
            let group = convert::channel_id(group);
            raw[offset]["channel"] = serde_json::json!(group);
            message::set_tool_calls(w, mid, &raw)?;
            Ok((group, opening))
        })
        .map_err(world_err)
    }

    /// Take one of the people an invitation named: the same path as adding by hand.
    pub(crate) async fn open_invite_impl(
        &self,
        msg: &MessageId,
        action: u32,
        person: &PersonId,
    ) -> ApiResult<ChannelId> {
        let invalid = || ApiError::Invalid {
            field: "action".into(),
        };
        let stored = message::get(&self.w(), convert::world_message(msg)?).map_err(world_err)?;
        let Some((_, ToolAction::InviteToGroup { channel, persons })) =
            actions(stored.tool_calls.as_ref()).nth(action as usize)
        else {
            return Err(invalid());
        };
        if !persons.iter().any(|p| p.id == *person) {
            return Err(invalid());
        }
        self.add_members_impl(&channel, vec![person.clone()])
            .await?;
        Ok(channel)
    }

    pub(crate) async fn add_members_impl(
        &self,
        ch: &ChannelId,
        persons: Vec<PersonId>,
    ) -> ApiResult<()> {
        let id = convert::world_channel(ch)?;
        // The host is no roster person: it joins a group by its own id.
        let (host, persons): (Vec<_>, Vec<_>) =
            persons.into_iter().partition(|p| p.0 == HOST_MEMBER);
        for p in &persons {
            self.require_available(p)?;
        }
        let ids: Vec<world::PersonId> = persons.iter().map(world_person).collect();
        let mut added = channel::add_members(&self.w(), id, &ids).map_err(world_err)?;
        if !host.is_empty() && channel::add_host(&self.w(), id).map_err(world_err)? {
            added.push(world::PersonId::from(HOST_MEMBER));
        }
        if added.is_empty() {
            return Ok(());
        }
        self.changed(vec![WorldChange::Channel { id: ch.clone() }]);
        let joined = added.iter().map(|p| PersonId(p.0.clone())).collect();
        self.ports
            .agent
            .members_changed(ch.clone(), joined, Vec::new())
            .await
    }

    pub(crate) async fn remove_member_impl(
        &self,
        ch: &ChannelId,
        person: &PersonId,
    ) -> ApiResult<()> {
        let id = convert::world_channel(ch)?;
        let left = if person.0 == HOST_MEMBER {
            channel::remove_host(&self.w(), id)
        } else {
            channel::remove_member(&self.w(), id, &world_person(person))
        }
        .map_err(world_err)?;
        if !left {
            return Ok(());
        }
        self.changed(vec![WorldChange::Channel { id: ch.clone() }]);
        self.ports
            .agent
            .members_changed(ch.clone(), Vec::new(), vec![person.clone()])
            .await
    }

    pub(crate) fn delete_group_impl(&self, ch: &ChannelId) -> ApiResult<()> {
        let id = convert::world_channel(ch)?;
        let now = self.now().ms;
        {
            let w = self.w();
            if channel::get(&w, id).map_err(world_err)?.kind != world::ChannelKind::Group {
                return Err(ApiError::Invalid {
                    field: "channel".into(),
                });
            }
            channel::delete_group(&w, id, now).map_err(world_err)?;
        }
        self.changed(vec![WorldChange::Channel { id: ch.clone() }]);
        Ok(())
    }
}

impl Engine {
    // ---- read-aloud ----

    fn tts_role(&self) -> ApiResult<Option<(api::endpoints::Profile, String)>> {
        let endpoints = self.current_endpoints();
        let Some(role) = endpoints.roles.clone().and_then(|r| r.tts) else {
            return Ok(None);
        };
        let profile = endpoints
            .profile(&role.profile)
            .cloned()
            .ok_or(ApiError::NotFound)?;
        Ok(Some((profile, role.model)))
    }

    /// One message's speech, from the cache when it was synthesised before.
    pub(crate) async fn tts_play_impl(&self, id: &MessageId) -> ApiResult<MediaFile> {
        let _access = self.endpoint_reader()?;
        let (profile, model) = self.tts_role()?.ok_or(ApiError::Invalid {
            field: "tts".into(),
        })?;
        let (text, voice) = {
            let w = self.w();
            let m = message::get(&w, convert::world_message(id)?).map_err(world_err)?;
            let voice = match m.author.person() {
                Some(p) => settings::voice(&w, p).map_err(world_err)?,
                None => None,
            };
            (m.text, voice)
        };
        let (open, close) = self.corpus.as_ref().map_or_else(
            || (String::new(), String::new()),
            |c| c.manifest.scene_marker.clone(),
        );
        let text = spoken(&text, &open, &close);
        if text.trim().is_empty() {
            return Err(ApiError::Invalid {
                field: "message".into(),
            });
        }
        let stem = media::stem(&[&profile.name, &model, voice.as_deref().unwrap_or(""), &text]);
        let file = |p: std::path::PathBuf| MediaFile {
            path: p.to_string_lossy().into_owned(),
        };
        if let Some(path) = self.media.get("tts", &stem) {
            return Ok(file(path));
        }
        let speech = self
            .ports
            .llm
            .speech(&profile, &model, voice.as_deref(), &text)
            .await?;
        let path = self
            .media
            .put("tts", &stem, &speech.ext, &speech.bytes)
            .map_err(io)?;
        Ok(file(path))
    }

    pub(crate) async fn tts_voices_impl(&self) -> ApiResult<Vec<String>> {
        let _access = self.endpoint_reader()?;
        match self.tts_role()? {
            Some((profile, model)) => self.ports.llm.voices(&profile, &model).await,
            None => Ok(Vec::new()),
        }
    }
}

impl ActiveSave<'_> {
    pub(crate) fn set_voice_impl(&self, person: &PersonId, voice: Option<String>) -> ApiResult<()> {
        if self.corpus()?.person(&person.0).is_none() {
            return Err(ApiError::NotFound);
        }
        let key = settings::voice_key(&world_person(person));
        let w = self.w();
        match voice.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            Some(v) => settings::set(&w, &key, &v),
            None => settings::unset(&w, &key),
        }
        .map_err(world_err)
    }
}

#[cfg(test)]
mod tests {
    use super::spoken;

    #[test]
    fn scene_lines_are_not_read() {
        assert_eq!(
            spoken("*waves*\nHello. *sits* Well.\n*leaves*", "*", "*"),
            "Hello. *sits* Well."
        );
        assert_eq!(spoken("(a) b", "(", ")"), "(a) b");
        assert_eq!(spoken("plain", "", ""), "plain");
        assert_eq!(spoken("Yes. [#voice:ab12] Go.", "*", "*"), "Yes. Go.");
        assert_eq!(spoken("[# not an id] ok", "*", "*"), "[# not an id] ok");
    }
}
