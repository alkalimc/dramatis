//! What the app calls: a user turn, a wrap-up, presence, a rename.
//!
//! A user turn is two steps so the command can return at once: [`Agent::post`] stores
//! and echoes the user's message, [`Agent::respond`] runs the replies (streamed as
//! events). [`Agent::send`] does both.
//!
//! The host's mode and memory tools run only on a turn the user wrote: a [`Posted`]
//! from the host channel carries `authorized = true`, every harness turn (presence,
//! digest, introduction) carries `false`. Whether the user's words actually ask for the
//! change is the model's reading; that only the user's own turn can carry it is the
//! harness's guarantee.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use api::events::{AwayChanged, MessageAdded, Notification, WorldChange};
use world::presence::{Activity, Digest};
use world::quota::{self, Band, CallKind, Decision};
use world::seed::{self, Opening, SeedKind, WordsHit};
use world::wrapup::Summary;
use world::{
    Actor, Call, ChannelId, ChannelKind, MessageId, MonthDay, PersonId, Shape, bond, channel, fact,
    message, session, settings,
};

use crate::address::Audience;
use crate::agent::{Agent, Event};
use crate::assemble::{self, Member};
use crate::diag;
use crate::error::{Error, Result, timestamp};
use crate::request::{self, Image};
use crate::session::{LogKind, Turn};
use crate::text::Names;
use crate::view;
use crate::wrapup_json;
use media::picture;

/// Most characters of the user's earlier message that join the automatic search's query.
const EARLIER_QUERY_CHARS: usize = 300;

/// Most characters of a quoted message the model is told.
const REPLY_SNIPPET_CHARS: usize = 40;

/// Most memories the wrap-up shows as already held.
/// How much of the full wrap-up instruction identifies it in a log, in characters.
const WRAPUP_HEAD: usize = 24;
const WRAPUP_KNOWN_MAX: usize = 16;

/// Where a message is forwarded to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forward {
    Person(PersonId),
    Host,
    Favorites,
}

/// Most of a group's answers, in characters, the host is shown when it reports back.
const REPORT_CHARS: usize = 3000;

/// A stored user turn. Keep a clone to retry a failed endpoint call.
/// Only the posting agent can answer it, and only while the row still matches.
#[derive(Debug, Clone)]
pub struct Posted {
    owner: Weak<Mutex<world::World>>,
    pub(crate) original: message::Message,
    pub(crate) text: String,
    image: Option<Image>,
    authorized: bool,
}

impl Posted {
    pub(crate) fn new(
        agent: &Agent,
        original: message::Message,
        text: String,
        image: Option<Image>,
        authorized: bool,
    ) -> Self {
        Self {
            owner: Arc::downgrade(&agent.world),
            original,
            text,
            image,
            authorized,
        }
    }

    pub fn message(&self) -> MessageId {
        self.original.id
    }

    pub fn authorized(&self) -> bool {
        self.authorized
    }
}

/// A line a person was asked to post in a group: who, where, and the words.
type Said = Option<(PersonId, ChannelId, String)>;

/// Longest line a person posts in a group for the user, in characters.
pub(crate) const SAY_MAX: usize = 400;

/// What a presence step did.
#[derive(Debug, Clone, PartialEq)]
pub struct PresenceOutcome {
    pub digest: Digest,
    /// Whether the host said something.
    pub host_spoke: bool,
    pub opened: Option<(PersonId, ChannelId)>,
}

/// The caller can be cancelled while a tool hook or the guest is still running.
struct Visit<'a> {
    agent: &'a Agent,
    turn: &'a mut Turn,
}

impl Drop for Visit<'_> {
    fn drop(&mut self) {
        if let Some(guest) = self.turn.joined.take() {
            let conn = self.agent.db();
            if let Ok(Some(s)) = session::current(&conn, self.turn.channel, &guest.person)
                && s.cause == session::Cause::Join
            {
                let _ = session::close(&conn, s.id, self.agent.now().ms);
            }
        }
    }
}

impl Agent {
    // ---- user turns ----

    /// Store the user's message and echo it. Nothing is sent to a model yet.
    pub fn post(&self, channel: ChannelId, text: &str, image: Option<Image>) -> Result<Posted> {
        self.post_reply(channel, text, image, None)
    }

    /// [`Agent::post`] as the answer to an earlier message of the same channel.
    pub fn post_reply(
        &self,
        channel: ChannelId,
        text: &str,
        image: Option<Image>,
        reply_to: Option<MessageId>,
    ) -> Result<Posted> {
        let meta = projection::meta::MessageMeta::default();
        self.post_with(channel, text, image, &meta, reply_to)
    }

    /// Forward a stored message. To a person or the host it is posted in their direct
    /// channel as the user's message, marked as a forwarded copy of the original author's
    /// words; the posted message's `text` is what the model is told, and the result is
    /// to be answered with [`Agent::respond`]. To the favorites it is kept as its original
    /// author wrote it, and there is nothing to answer (`None`).
    pub fn forward(&self, id: MessageId, to: &Forward) -> Result<(ChannelId, Option<Posted>)> {
        let (stored, meta) = {
            let conn = self.db();
            let stored = message::get(&conn, id)?;
            let meta = projection::meta::MessageMeta::of(stored.attachment.as_ref());
            (stored, meta)
        };
        if meta.service {
            return Err(Error::Invalid("not someone's words".into()));
        }
        // A forwarded copy keeps its first author.
        let origin = meta
            .forwarded_from
            .as_deref()
            .map_or_else(|| stored.author.clone(), Actor::parse);
        let text = api::cites::strip(&stored.text);
        let kept = projection::meta::MessageMeta {
            picture: meta.picture.clone(),
            picture_lost: meta.picture_lost,
            ..projection::meta::MessageMeta::default()
        };
        if matches!(to, Forward::Favorites) {
            let now = self.now();
            let conn = self.db();
            let fav = channel::favorites(&conn)?;
            let saved = projection::meta::MessageMeta {
                cites: meta.cites.clone(),
                confidence: meta.confidence,
                // A copy of a copy still says when the words were first written.
                original_at: Some(meta.original_at.unwrap_or(stored.at)),
                ..kept
            };
            let attachment = (!saved.is_empty())
                .then(|| serde_json::to_value(&saved))
                .transpose()?;
            let new = message::append_saved(
                &conn,
                fav,
                &origin,
                &stored.text,
                attachment.as_ref(),
                now.ms,
            )?;
            let shown = view::message(&conn, &message::get(&conn, new)?, now.offset_min);
            drop(conn);
            self.emit(Event::MessageAdded(MessageAdded { message: shown }));
            self.changed(vec![WorldChange::Channel {
                id: view::channel_id(fav),
            }]);
            return Ok((fav, None));
        }
        let ch = match to {
            Forward::Person(p) => self.open_direct(p)?,
            _ => channel::host(&self.db())?,
        };
        let image = kept
            .picture
            .as_deref()
            .and_then(|hash| world::picture::get(&self.db(), hash).ok().flatten())
            .map(|(mime, bytes)| Image {
                mime,
                data_base64: media::base64_encode(&bytes),
            });
        let meta = projection::meta::MessageMeta {
            forwarded_from: Some(origin.as_str().to_owned()),
            ..kept
        };
        let mut posted = self.post_with(ch, &text, image, &meta, None)?;
        // The model gets the sentence, not the bare words.
        let names = self.names()?;
        let author = match &origin {
            Actor::User => names.user().to_owned(),
            Actor::Host => self.corpus.host_name.clone(),
            Actor::Person(p) => self.display(p.as_str())?,
        };
        posted.text = self.corpus.wording.fill(
            "harness.forwarded",
            &names,
            &[("author", &author), ("text", &text)],
        );
        // What someone else said is not the user's order to the host.
        posted.authorized = false;
        Ok((ch, Some(posted)))
    }

    fn post_with(
        &self,
        channel: ChannelId,
        text: &str,
        image: Option<Image>,
        meta: &projection::meta::MessageMeta,
        reply_to: Option<MessageId>,
    ) -> Result<Posted> {
        if text.trim().is_empty() && image.is_none() {
            return Err(Error::Invalid("empty message".into()));
        }
        // Validate before ending away mode or opening a write transaction.
        // Keep the bytes paired with the exact image sent to the model.
        let image = if let Some(image) = image {
            let kind = self.log_kind(&self.db(), channel)?;
            let max = self
                .role_for(kind)
                .ok()
                .and_then(|(role, _)| role.model.max_image_bytes);
            Some(
                picture::prepare(image, &self.config.agent.picture, max)
                    .map_err(|_| Error::InvalidImage)?,
            )
        } else {
            None
        };
        let favorites = channel::get(&self.db(), channel)?.is_favorites();
        // Writing to anyone means he is back; a note to himself is to no one.
        if !favorites {
            self.end_away(true)?;
        }
        let now = self.now();
        let conn = self.db();
        let ch = channel::get(&conn, channel)?;
        if let Some(p) = ch.person() {
            self.available(&conn, p)?;
        }
        // The picture as shrunk goes into the save with the message: it is what the log
        // keeps too, and no cache or file outside the save can lose it.
        let stored = world::atomic(&conn, |conn| {
            let mut meta = meta.clone();
            if let Some((i, bytes)) = &image {
                meta.picture = Some(world::picture::put(conn, &i.mime, bytes)?);
            }
            let attachment = (!meta.is_empty())
                .then(|| serde_json::to_value(&meta))
                .transpose()
                .map_err(|e| world::Error::Invalid(e.to_string()))?;
            let id = message::append(
                conn,
                channel,
                &Actor::User,
                text,
                None,
                attachment.as_ref(),
                now.ms,
            )?;
            if let Some(r) = reply_to {
                message::set_reply_to(conn, id, r)?;
            }
            session::touch_channel(conn, channel, now.ms)?;
            message::get(conn, id)
        })?;
        let host = ch.is_host_channel();
        let shown = view::message(&conn, &stored, now.offset_min);
        drop(conn);
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(Posted::new(
            self,
            stored,
            text.to_owned(),
            image.map(|(image, _)| image),
            host,
        ))
    }

    /// Run the replies to a posted message. Errors after the message was stored (the
    /// endpoint failed, the quota ran out) leave it stored.
    pub async fn respond(&self, posted: Posted) -> Result<()> {
        if !Weak::ptr_eq(&posted.owner, &Arc::downgrade(&self.world)) {
            return Err(Error::Invalid(
                "the turn belongs to a different agent".into(),
            ));
        }
        let result = self.respond_inner(posted).await;
        // What the host asked to post goes out now that its channel is free.
        let posts = self.flush_posts().await;
        let result = result.and(posts);
        if matches!(result, Err(Error::RateLimited { .. })) {
            // The app shows only events, so the host says it in its own channel.
            self.host_line("host.rate_limited", &[])?;
        }
        result
    }

    async fn respond_inner(&self, posted: Posted) -> Result<()> {
        // Nobody answers a note in the favorites.
        if channel::get(&self.db(), posted.original.channel)?.is_favorites() {
            return Ok(());
        }
        let mut said = None;
        let first = {
            let _turn = self.lock_channel(posted.original.channel).await;
            // Taken back between the post and now: nothing to answer.
            match message::get(&self.db(), posted.message()) {
                Ok(m) if m == posted.original => {}
                Ok(_) | Err(world::Error::NotFound { .. }) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            let ch = channel::get(&self.db(), posted.original.channel)?;
            if let Decision::Exhausted { release_at } = self.decide(CallKind::UserInitiated)? {
                self.exhausted_line(release_at)?;
                return Err(Error::QuotaExhausted { release_at });
            }
            if ch.is_host_channel() {
                self.host_turn(&posted).await
            } else if ch.kind == ChannelKind::Group {
                self.group_turn(&posted).await
            } else {
                let person = ch.person().cloned().ok_or_else(|| {
                    Error::Invalid(format!("channel {} has no owner", posted.original.channel))
                })?;
                self.direct_turn(&posted, &person).await.map(|s| said = s)
            }
        };
        // The line a person was asked to post in a group goes out after the direct chat's
        // lock is released, for the same reason.
        let posted_say = match (&first, said) {
            (Ok(()), Some((person, group, words))) => {
                self.say_in_group(&person, group, &words).await
            }
            _ => Ok(()),
        };
        first.and(posted_say)
    }

    /// Take back the user's `message` and everything after it in `ch` ([`world::rewind`]),
    /// returning its text. Refused while a turn holds the channel.
    pub fn rewind(&self, ch: ChannelId, message: MessageId) -> Result<String> {
        self.prepare_rewind(ch, message)?()
    }

    /// Validate before the bridge cancels a running reply. The returned
    /// operation checks the original row again under the channel and DB locks.
    pub fn prepare_rewind(
        &self,
        ch: ChannelId,
        message: MessageId,
    ) -> Result<impl FnOnce() -> Result<String> + '_> {
        let stored = world::rewind::target(&self.db(), ch, message)?;
        if projection::meta::MessageMeta::of(stored.attachment.as_ref()).service {
            return Err(Error::Invalid("not the user's own message".into()));
        }
        Ok(move || self.apply_rewind(stored))
    }

    fn apply_rewind(&self, stored: message::Message) -> Result<String> {
        let ch = stored.channel;
        let message = stored.id;
        let _turn = self.try_lock_channel(ch).ok_or(Error::Busy)?;
        let out = world::atomic(&self.db(), |conn| {
            if message::get(conn, message)? != stored {
                return Err(world::Error::Invalid("the message changed".into()));
            }
            world::rewind::rewind(conn, ch, message)
        })?;
        self.emit(Event::Rewound(api::events::Rewound {
            channel: crate::view::channel_id(ch),
            from: crate::view::message_id(message),
        }));
        let mut changes: Vec<WorldChange> = out
            .facts
            .iter()
            .map(|f| WorldChange::Fact {
                id: view::fact_id(*f),
            })
            .collect();
        changes.push(WorldChange::Digest);
        self.changed(changes);
        Ok(out.text)
    }

    /// `post` then `respond`.
    pub async fn send(
        &self,
        channel: ChannelId,
        text: &str,
        image: Option<Image>,
    ) -> Result<MessageId> {
        let posted = self.post(channel, text, image)?;
        let id = posted.message();
        self.respond(posted).await?;
        Ok(id)
    }

    pub(crate) fn decide(&self, kind: CallKind) -> Result<Decision> {
        let now = self.now();
        let conn = self.db();
        let tier = settings::intensity(&conn)?;
        Ok(quota::can_call(
            &conn,
            tier,
            kind,
            now.ms,
            &self.config.world.quota,
        )?)
    }

    /// The host's fixed line when the quota is used up: no model call.
    fn exhausted_line(&self, release_at: Option<i64>) -> Result<()> {
        let when = release_at
            .map(|ms| world::clock::local_time(self.now().at(ms)))
            .unwrap_or_default();
        self.host_line("host.quota_exhausted", &[("when", &when)])
    }

    /// A fixed line of the host's, from the corpus wording, shown in its channel.
    fn host_line(&self, key: &str, fields: &[(&str, &str)]) -> Result<()> {
        let now = self.now();
        let names = self.names()?;
        let text = self.corpus.wording.fill(key, &names, fields);
        let conn = self.db();
        let host = channel::host(&conn)?;
        let id = message::append(&conn, host, &Actor::Host, &text, None, None, now.ms)?;
        let stored = message::get(&conn, id)?;
        let shown = view::message(&conn, &stored, now.offset_min);
        drop(conn);
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(())
    }

    /// The user's entry: their words verbatim, then the harness's lines and material, then
    /// what the enabled plugins add to this turn.
    pub(crate) async fn user_entry(
        &self,
        turn: &Turn,
        seg: world::SegmentId,
        posted: &Posted,
        lines: &[String],
    ) -> Result<()> {
        // Plugin hook `prompt`: this turn's lines, after the cached prefix and before the
        // context line.
        let plugin_lines = self.plugin_lines(turn, &posted.text).await;
        let text = self.user_entry_text(seg, posted, lines, &plugin_lines)?;
        self.append_user(seg, &text, posted.image.as_ref())
    }

    /// Compose the question separately so regeneration can commit the prefix,
    /// log entry and message removal together without reacquiring the world lock.
    pub(crate) fn user_entry_text(
        &self,
        seg: world::SegmentId,
        posted: &Posted,
        lines: &[String],
        plugin_lines: &[String],
    ) -> Result<String> {
        let before = message::history(
            &self.db(),
            posted.original.channel,
            Some(posted.message()),
            50,
        )?;
        let since = before
            .iter()
            .rev()
            .find(|m| m.author == Actor::User)
            .map(|m| m.at);
        let future = crate::focus::matches(
            &self.corpus.wording,
            "harness.future",
            &posted.text.to_ascii_lowercase(),
        );
        let context = self.dated_context(seg, since, future)?;
        // The id a later reply may quote this message by.
        let tag = assemble::message_tag(posted.message());
        let words = match self.reply_line(seg, posted)? {
            Some(quote) => format!("{quote}\n{}", posted.text),
            None => posted.text.clone(),
        };
        let mut parts: Vec<&str> = vec![&words, &tag];
        parts.extend(lines.iter().map(String::as_str));
        parts.extend(plugin_lines.iter().map(String::as_str));
        parts.push(&context);
        Ok(assemble::entry(&parts))
    }

    /// The sentence that says which earlier message a user turn answers.
    fn reply_line(&self, seg: world::SegmentId, posted: &Posted) -> Result<Option<String>> {
        let Some(target) = posted.original.reply_to else {
            return Ok(None);
        };
        let Ok(mut quoted) = message::get(&self.db(), target) else {
            return Ok(None);
        };
        let names = self.segment_names(seg)?;
        let who = match &quoted.author {
            Actor::User => names.user().to_owned(),
            Actor::Host => self.corpus.host_name.clone(),
            Actor::Person(p) => self.display(p.as_str())?,
        };
        let w = &self.corpus.wording;
        let ctx = self.ctx(&names);
        // Bound the quoted words before adding attribution, which can itself
        // be longer than the entire snippet in some languages.
        quoted.text = assemble::snippet(&quoted.text, ctx.scene, REPLY_SNIPPET_CHARS);
        if quoted.text.is_empty() {
            quoted.text = w.fill("harness.reply_to.picture", &names, &[]);
        }
        let snippet = self.history_text(&names, &quoted)?;
        Ok(Some(w.fill(
            "harness.reply_to",
            &names,
            &[("name", &who), ("text", &snippet)],
        )))
    }

    async fn host_turn(&self, posted: &Posted) -> Result<()> {
        let mut turn = Turn::new(posted.original.channel, Actor::Host, Shape::Host);
        turn.authorized = posted.authorized;
        if posted.authorized {
            turn.note_source = Some(posted.text.clone());
        }
        let seg = self
            .ensure_segment(posted.original.channel, Some(posted.message()))
            .await?;
        self.user_entry(&turn, seg, posted, &[]).await?;
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await
    }

    async fn direct_turn(&self, posted: &Posted, person: &PersonId) -> Result<Said> {
        let now = self.now();
        {
            let conn = self.db();
            self.available(&conn, person)?;
            session::open(
                &conn,
                posted.original.channel,
                person,
                session::Budget::User,
                session::Cause::Addressed,
                now.ms,
            )?;
        }
        let seg = self
            .ensure_segment(posted.original.channel, Some(posted.message()))
            .await?;
        let speaker = Actor::Person(person.clone());
        let mut turn = Turn::new(posted.original.channel, speaker.clone(), Shape::Direct);
        let mut lines = Vec::new();
        // A colleague spoke here since the owner last did: say who answers now, or the
        // log's last voice carries on.
        if self.last_voice(posted)?.is_some_and(|p| &p != person) {
            let names = self.segment_names(seg)?;
            let name = self.display(person.as_str())?;
            lines.push(
                self.corpus
                    .wording
                    .fill("harness.speaker", &names, &[("name", &name)]),
            );
        }
        lines.extend(self.posted_material(
            seg,
            &mut turn,
            posted,
            &self.display(person.as_str())?,
        )?);
        self.user_entry(&turn, seg, posted, &lines).await?;
        self.drive(&mut turn, Some(&posted.text)).await?;
        self.replied(posted.original.channel, person)?;
        Ok(turn
            .say
            .take()
            .map(|(group, words)| (person.clone(), group, words)))
    }

    /// The person who wrote the last person message before `posted` in its channel.
    fn last_voice(&self, posted: &Posted) -> Result<Option<PersonId>> {
        let before = message::history(
            &self.db(),
            posted.original.channel,
            Some(posted.message()),
            8,
        )?;
        Ok(before.into_iter().rev().find_map(|m| match m.author {
            Actor::Person(p) => Some(p),
            _ => None,
        }))
    }

    pub(crate) fn posted_material(
        &self,
        seg: world::SegmentId,
        turn: &mut Turn,
        posted: &Posted,
        name: &str,
    ) -> Result<Vec<String>> {
        if let Some(material) = self.conversation_material(seg, turn, posted.message())? {
            return Ok(material);
        }
        let query = self.posted_query(posted, name)?;
        self.attachment(
            seg,
            turn,
            &query,
            crate::focus::addressed(&posted.text, name),
            Vec::new(),
        )
    }

    /// A quoted message is a more precise anchor than the most recent topic.
    fn posted_query(&self, posted: &Posted, name: &str) -> Result<String> {
        let text = crate::focus::addressed(&posted.text, name);
        if let Some(id) = posted.original.reply_to
            && crate::focus::intent(&self.corpus.wording, text) == crate::focus::Intent::Followup
            && let Ok(quoted) = message::get(&self.db(), id)
            && quoted.channel == posted.original.channel
            && quoted.id.0 < posted.message().0
            && !quoted.text.trim().is_empty()
        {
            return Ok(quoted.text.chars().take(EARLIER_QUERY_CHARS).collect());
        }
        self.retrieval_query(posted.original.channel, text, Some(posted.message()))
    }

    /// Only a follow-up with no subject borrows a topic. Keep walking through
    /// consecutive follow-ups, stopping at a change to ordinary conversation.
    pub(crate) fn retrieval_query(
        &self,
        ch: ChannelId,
        latest: &str,
        before: Option<MessageId>,
    ) -> Result<String> {
        use crate::focus::{Intent, intent, topic};
        let wording = &self.corpus.wording;
        match intent(wording, latest) {
            Intent::Conversation => return Ok(String::new()),
            Intent::Topic => return Ok(topic(wording, latest).to_owned()),
            Intent::Followup => {}
        }
        let earlier = message::history(&self.db(), ch, before, 16)?;
        for m in earlier.iter().rev().filter(|m| original_user(m)) {
            match intent(wording, &m.text) {
                Intent::Conversation => break,
                Intent::Followup => continue,
                Intent::Topic => {
                    return Ok(topic(wording, &m.text)
                        .chars()
                        .take(EARLIER_QUERY_CHARS)
                        .collect());
                }
            }
        }
        Ok(latest.to_owned())
    }

    /// Strip only a leading roster id in a question like “Ann's height?”
    /// when the follow-up asks about the current speaker. Never rewrite
    /// the stored message, or remove a short name from an English word.
    fn without_subject<'a>(&self, query: &'a str) -> Result<&'a str> {
        let ix = self.ix();
        let q = query.trim_start();
        let ends: Vec<_> = q.char_indices().skip(1).take(32).map(|(i, _)| i).collect();
        let word = |c: char| c.is_ascii_alphanumeric();
        for i in ends.into_iter().rev() {
            let (name, rest) = q.split_at(i);
            if !(name.ends_with(word) && rest.starts_with(word))
                && (ix.folio().person(name)?.is_some()
                    || ix.folio().persons_for_alias(name)?.len() == 1)
                && rest.chars().any(char::is_alphanumeric)
            {
                return Ok(rest.trim_start());
            }
        }
        Ok(query)
    }

    /// The retrieval attachment of a turn for its speaker. When the user asks about the
    /// speaker's own past, including in a follow-up question, the
    /// search runs over the speaker's own units first, so the answer rests on their story
    /// and dossier and not on whatever else matched the words; this does not depend on the
    /// endpoint offering a search tool. With nothing of their own to find it falls back to
    /// the general search.
    fn attachment(
        &self,
        seg: world::SegmentId,
        turn: &mut Turn,
        query: &str,
        latest: &str,
        persons: Vec<String>,
    ) -> Result<Vec<String>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let w = &self.corpus.wording;
        let followup = crate::focus::about_speaker(w, latest);
        let query = if followup {
            self.without_subject(query)?
        } else {
            query
        };
        let terms = self.ix().segmenter().segment_for_query(query);
        let seen = self.auto_seen(seg, &terms)?;
        let own = turn
            .speaker
            .person()
            .filter(|_| {
                !latest.is_empty()
                    && (followup
                        || crate::focus::past(w, query)
                        || crate::focus::matches(w, "harness.personal", &query.to_lowercase()))
            })
            .map(|p| vec![p.as_str().to_owned()]);
        let mut resp = None;
        if let Some(own) = own {
            let r = self.retrieve(turn.channel, &turn.speaker, query, own, &seen)?;
            if !r.hits.is_empty() || !r.excluded.is_empty() {
                resp = Some(r);
            }
        }
        let resp = match resp {
            Some(r) => r,
            None => self.retrieve(turn.channel, &turn.speaker, query, persons, &seen)?,
        };
        let names = self.segment_names(seg)?;
        let (role, _) = self.role_for(self.turn_kind(turn)?)?;
        let roll = &self.config.agent.roll;
        let window = roll.window(role.model.context_window);
        let m = crate::focus::material(
            &self.ctx(&names),
            resp,
            &seen,
            self.config.agent.retrieve.low_hits as usize,
            !self.low_noted(seg)?,
            turn.speaker
                .person()
                .map(|p| self.display(p.as_str()))
                .transpose()?
                .as_deref(),
            assemble::PassageBudget {
                bytes: crate::focus::BYTES.min(roll.eighth_bytes(window)),
                terms: &terms,
            },
        );
        turn.level = m.level;
        turn.shown.extend(m.shown);
        turn.material = m.text.clone();
        let mut lines = vec![m.text];
        if crate::focus::matches(w, "harness.claim_cues", &latest.to_lowercase()) {
            // Answer a reported claim with its actual degree of certainty.
            // Keep this local to the question so earlier cached turns do not change.
            lines.push(w.fill("harness.claim_check", &names, &[]));
        }
        Ok(lines)
    }

    /// He replied: the session spends a reply and trust grows by a shared turn.
    pub(crate) fn replied(&self, ch: ChannelId, person: &PersonId) -> Result<()> {
        let now = self.now();
        let conn = self.db();
        world::atomic(&conn, |conn| {
            world::trust::shared_turn(conn, ch, person, &self.config.world.trust)?;
            session::replied(conn, ch, person, now.ms)?;
            Ok(())
        })?;
        drop(conn);
        self.changed(vec![WorldChange::Trust {
            person: view::person_id(person),
        }]);
        Ok(())
    }

    /// Run a turn; a colleague it pulls in answers once, and that answer ends the turn.
    pub(crate) async fn drive(&self, turn: &mut Turn, question: Option<&str>) -> Result<()> {
        let visit = Visit { agent: self, turn };
        self.run(visit.turn, self.config.agent.turn_loop.max_steps)
            .await?;
        if let Some(joined) = &visit.turn.joined {
            self.join_turn(
                visit.turn.channel,
                joined,
                visit.turn.shape,
                question.unwrap_or_default(),
            )
            .await?;
        }
        Ok(())
    }

    /// Only the question travels to a visitor. The owner keeps their original log.
    async fn join_turn(
        &self,
        ch: ChannelId,
        joined: &session::Joined,
        shape: Shape,
        question: &str,
    ) -> Result<()> {
        let seg = self.current_segment(ch)?;
        let names = self.segment_names(seg)?;
        let name = self.display(joined.person.as_str())?;
        let persona = self
            .corpus
            .personas
            .person(self.ix().folio(), joined.person.as_str())?
            .ok_or_else(|| Error::NoPersona(joined.person.clone()))?;
        let section = assemble::persona_section(
            &self.ctx(&names),
            &Member::Person {
                name: &name,
                persona: &persona,
            },
        );
        let line = self
            .corpus
            .wording
            .fill("harness.joined", &names, &[("name", &name)]);
        let mut turn = Turn::new(ch, Actor::Person(joined.person.clone()), shape);
        let context = self.context_line(seg, None)?;
        turn.guest_context = Some((section, assemble::entry(&[&line, question, &context])));
        self.append_user(seg, &line, None)?;
        self.run(&mut turn, 1).await?;
        if turn.message.is_some() {
            self.replied(ch, &joined.person)?;
        }
        Ok(())
    }

    /// Whether a segment shows a memory `person` may not recall.
    fn hides_from(&self, seg: world::SegmentId, person: &PersonId) -> Result<bool> {
        let seen = self.seen(seg)?;
        let conn = self.db();
        for id in seen {
            // Memory ids are `m<fact id>`; unit ids are hex hashes and never start so.
            let Some(n) = id.strip_prefix('m').and_then(|r| r.parse::<i64>().ok()) else {
                continue;
            };
            if !fact::can_see(&conn, person, world::FactId(n))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn log_has_persona(&self, seg: world::SegmentId, names: &Names, name: &str) -> Result<bool> {
        let marker = assemble::persona_marker(&self.ctx(names), name);
        let log = self.log(seg)?;
        let has = |t: &str| t.lines().any(|l| l == marker);
        Ok(log.system.iter().any(|t| has(t))
            || log.items.iter().flat_map(request::harness_texts).any(has))
    }

    /// The segment of a group a member is about to speak in. A group's log is shared, so
    /// someone added after it opened already reads everything said so far; what he lacks
    /// is his own persona, which enters as an entry. If the log shows a memory he may not
    /// recall, it rolls over first, as when a colleague is pulled into a talk.
    async fn admit(
        &self,
        ch: ChannelId,
        seg: world::SegmentId,
        person: &PersonId,
        before: Option<MessageId>,
    ) -> Result<world::SegmentId> {
        let name = self.display(person.as_str())?;
        let names = self.segment_names(seg)?;
        if self.log_has_persona(seg, &names, &name)? {
            return Ok(seg);
        }
        let mut seg = seg;
        if self.hides_from(seg, person)? {
            self.run_wrapup(ch, false).await?;
            seg = self.open_segment(ch, None, Some(crate::session::Tail { before, span: None }))?;
            // The new prefix was built with him among the members.
            let names = self.segment_names(seg)?;
            if self.log_has_persona(seg, &names, &name)? {
                return Ok(seg);
            }
        }
        self.introduce(seg, person)?;
        Ok(seg)
    }

    /// Whether a member id stands for the host (see [`api::types::HOST_MEMBER`]).
    fn is_host_member(&self, who: &PersonId) -> bool {
        who.as_str() == api::types::HOST_MEMBER
    }

    /// A member's display name; the host's own name for the host.
    fn member_name(&self, who: &PersonId) -> Result<String> {
        if self.is_host_member(who) {
            return Ok(self.corpus.host_name.clone());
        }
        self.display(who.as_str())
    }

    /// Append the host's in-world layer to a group's segment as an entry, as for a person.
    fn introduce_host(&self, seg: world::SegmentId) -> Result<()> {
        let names = self.segment_names(seg)?;
        let section = assemble::persona_section(
            &self.ctx(&names),
            &Member::Host {
                name: &self.corpus.host_name,
                in_world: &self.corpus.personas.layers().in_world,
            },
        );
        self.append_user(seg, &assemble::entry(&[section.as_str()]), None)
    }

    /// Append a member's persona to a segment as an entry.
    fn introduce(&self, seg: world::SegmentId, person: &PersonId) -> Result<()> {
        let names = self.segment_names(seg)?;
        let name = self.display(person.as_str())?;
        let persona = self
            .corpus
            .personas
            .person(self.ix().folio(), person.as_str())?
            .ok_or_else(|| Error::NoPersona(person.clone()))?;
        let section = assemble::persona_section(
            &self.ctx(&names),
            &Member::Person {
                name: &name,
                persona: &persona,
            },
        );
        self.append_user(seg, &assemble::entry(&[section.as_str()]), None)
    }

    /// People were added to a group or taken out of it (the roster already changed): each
    /// change is a service line in the group, and the group's log says so too, so the
    /// members know who is there. A newcomer's persona enters the log here when nothing
    /// forbids it, else when he first speaks. Fixed wording, no model call.
    pub async fn members_changed(
        &self,
        ch: ChannelId,
        joined: &[PersonId],
        left: &[PersonId],
    ) -> Result<()> {
        let _turn = self.lock_channel(ch).await;
        let seg = world::log::current_id(&self.db(), ch)?;
        let names = match seg {
            Some(s) => self.segment_names(s)?,
            None => self.names_now(&self.db())?,
        };
        let mut said = Vec::new();
        for (who, key) in joined
            .iter()
            .map(|p| (p, "harness.joined"))
            .chain(left.iter().map(|p| (p, "harness.left")))
        {
            let name = self.member_name(who)?;
            said.push((
                who,
                key == "harness.joined",
                self.corpus.wording.fill(key, &names, &[("name", &name)]),
            ));
        }
        if let Some(seg) = seg {
            let mut lines = Vec::new();
            for (who, joining, text) in &said {
                if *joining {
                    let name = self.member_name(who)?;
                    let known = self.log_has_persona(seg, &names, &name)?;
                    if !known && self.is_host_member(who) {
                        self.introduce_host(seg)?;
                    } else if !known && !self.hides_from(seg, who)? {
                        self.introduce(seg, who)?;
                    }
                }
                lines.push(text.as_str());
            }
            self.append_user(seg, &assemble::entry(&lines), None)?;
        }
        for (_, _, text) in &said {
            self.service_line(ch, text)?;
        }
        self.changed(vec![WorldChange::Channel {
            id: view::channel_id(ch),
        }]);
        Ok(())
    }

    /// A group's name or description changed (the world already holds the new value): a
    /// service line in the group and a line in its log, so the members know. Fixed wording,
    /// no model call. Whoever edits a group calls this once per edit, through the engine's
    /// agent port (`AgentPort::group_changed`).
    pub async fn group_changed(&self, ch: ChannelId, what: api::port::GroupChange) -> Result<()> {
        use api::port::GroupChange::{Described, Renamed};
        let _turn = self.lock_channel(ch).await;
        let seg = world::log::current_id(&self.db(), ch)?;
        let names = match seg {
            Some(s) => self.segment_names(s)?,
            None => self.names_now(&self.db())?,
        };
        let (key, value) = match &what {
            Renamed(Some(v)) => ("harness.group.renamed", v.as_str()),
            Renamed(None) => ("harness.group.unnamed", ""),
            Described(Some(v)) => ("harness.group.described", v.as_str()),
            Described(None) => ("harness.group.undescribed", ""),
        };
        let text = self
            .corpus
            .wording
            .fill(key, &names, &[("text", value.trim())]);
        if let Some(seg) = seg {
            self.append_user(seg, &assemble::entry(&[text.as_str()]), None)?;
        }
        self.service_line(ch, &text)?;
        self.changed(vec![WorldChange::Channel {
            id: view::channel_id(ch),
        }]);
        Ok(())
    }

    /// A line only the user sees, in the user's voice, marked as a service line.
    fn service_line(&self, ch: ChannelId, text: &str) -> Result<()> {
        let meta = projection::meta::MessageMeta {
            service: true,
            ..projection::meta::MessageMeta::default()
        };
        let attachment =
            serde_json::to_value(&meta).map_err(|e| world::Error::Invalid(e.to_string()))?;
        let now = self.now();
        let conn = self.db();
        let id = message::append(
            &conn,
            ch,
            &Actor::User,
            text,
            None,
            Some(&attachment),
            now.ms,
        )?;
        let stored = message::get(&conn, id)?;
        let shown = view::message(&conn, &stored, now.offset_min);
        drop(conn);
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(())
    }

    /// Explicit mentions and replies have a fixed audience. Ordinary prose can
    /// still widen to a collective round or ask the classifier for help.
    async fn group_turn(&self, posted: &Posted) -> Result<()> {
        let (members, has_host) = {
            let conn = self.db();
            let ch = channel::get(&conn, posted.original.channel)?;
            let people = bond::filter_disabled(&conn, ch.persons())?;
            (self.corpus.personas.filter(people), ch.has(&Actor::Host))
        };
        let (mut targets, fixed) = self.group_addressees(posted, &members, has_host)?;
        if fixed {
            targets.truncate(self.config.agent.group.collective_max.max(1) as usize);
        }
        let host = targets.iter().position(|a| *a == Actor::Host);
        let named: Vec<_> = targets.iter().filter_map(Actor::person).cloned().collect();
        if let Some(at) = host {
            if fixed {
                // A host in the middle of an @ list speaks at its named position.
                // Only the first speaker writes the user's entry to the shared log.
                let (before, after) = named.split_at(at);
                if !before.is_empty() {
                    self.group_people_turn(posted, &members, before, true)
                        .await?;
                    if !self.unprompted_allowed()? {
                        return Ok(());
                    }
                }
                self.host_group_turn(posted.original.channel, before.is_empty().then_some(posted))
                    .await?;
                if !after.is_empty() {
                    let mut spoken = before.to_vec();
                    self.round(
                        posted.original.channel,
                        &mut spoken,
                        after.iter().cloned().collect(),
                        &[],
                    )
                    .await?;
                }
                return Ok(());
            }
            if named.is_empty() && !self.is_collective(&posted.text) {
                return self
                    .host_group_turn(posted.original.channel, Some(posted))
                    .await;
            }
        }
        self.group_people_turn(posted, &members, &named, fixed)
            .await?;
        if host.is_some() {
            self.host_group_turn(posted.original.channel, None).await?;
        }
        Ok(())
    }

    pub(crate) fn host_group_instructions(&self, ch: ChannelId, names: &Names) -> String {
        let w = &self.corpus.wording;
        assemble::entry(&[
            &w.fill("harness.host.manner", names, &[]),
            &w.fill("harness.host.group", names, &[("id", &ch.0.to_string())]),
            &assemble::guide(&self.ctx(names), self.config.frontend),
        ])
    }

    /// The host speaks in a group it is a member of, on the group's shared log but with its
    /// own model, tools and manner. `posted` is the user's message it answers (the entry
    /// that carries it); without one it speaks after the people have.
    async fn host_group_turn(&self, ch: ChannelId, posted: Option<&Posted>) -> Result<()> {
        let seg = self.ensure_segment(ch, posted.map(Posted::message)).await?;
        let names = self.segment_names(seg)?;
        let host_name = self.corpus.host_name.clone();
        if !self.log_has_persona(seg, &names, &host_name)? {
            self.introduce_host(seg)?;
        }
        let w = &self.corpus.wording;
        let key = if posted.is_some() {
            "harness.speaker"
        } else {
            "harness.chorus"
        };
        let mut lines = vec![w.fill(key, &names, &[("name", &host_name)])];
        let mut turn = Turn::new(ch, Actor::Host, Shape::Host);
        turn.private_instructions = Some(self.host_group_instructions(ch, &names));
        if let Some(p) = posted {
            turn.authorized = original_user(&p.original);
        }
        match posted {
            Some(p) => self.user_entry(&turn, seg, p, &lines).await?,
            None => {
                lines.push(self.context_line(seg, None)?);
                self.append_user(
                    seg,
                    &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
                    None,
                )?;
            }
        }
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await
    }

    async fn group_people_turn(
        &self,
        posted: &Posted,
        members: &[PersonId],
        mentioned: &[PersonId],
        fixed: bool,
    ) -> Result<()> {
        if members.is_empty() {
            return Ok(());
        }
        let now = self.now();
        let named = mentioned.first().cloned();
        // Only a free-form turn needs other members ranked for an interjection.
        let candidates = if fixed { mentioned } else { members };
        let ids: Vec<String> = candidates.iter().map(|p| p.0.clone()).collect();
        let people = self.ix().rank_participants(&posted.text, &ids)?;
        let hits: Vec<PersonId> = people
            .persons
            .iter()
            .map(|m| PersonId::from(m.person.as_str()))
            .collect();
        let turns = if fixed {
            mentioned.to_vec()
        } else {
            self.speakers(posted, members, mentioned, &hits).await?
        };
        let addressed = match turns.first() {
            Some(first) => first.clone(),
            None => {
                let Some(a) =
                    channel::address(&self.db(), posted.original.channel, named.as_ref(), &hits)?
                else {
                    return Ok(());
                };
                a
            }
        };
        session::open(
            &self.db(),
            posted.original.channel,
            &addressed,
            session::Budget::User,
            session::Cause::Addressed,
            now.ms,
        )?;
        let seg = self
            .ensure_segment(posted.original.channel, Some(posted.message()))
            .await?;
        let seg = self
            .admit(
                posted.original.channel,
                seg,
                &addressed,
                Some(posted.message()),
            )
            .await?;
        let names = self.segment_names(seg)?;
        let speaker = Actor::Person(addressed.clone());
        let mut turn = Turn::new(posted.original.channel, speaker, Shape::Group);
        let name = self.display(addressed.as_str())?;
        let mut lines =
            vec![
                self.corpus
                    .wording
                    .fill("harness.speaker", &names, &[("name", &name)]),
            ];
        lines.extend(self.posted_material(seg, &mut turn, posted, &name)?);
        self.user_entry(&turn, seg, posted, &lines).await?;
        self.drive(&mut turn, Some(&posted.text)).await?;
        self.replied(posted.original.channel, &addressed)?;

        // The round: the first speakers the address call chose, then whoever each reply
        // hands the turn to. It ends on an empty queue or the cap, and the user's next
        // message is the only thing that starts another.
        let handed = std::mem::take(&mut turn.hand_off);
        let mut spoken = vec![addressed.clone()];
        let queue = turns.iter().skip(1).cloned().collect();
        self.round(posted.original.channel, &mut spoken, queue, &handed)
            .await?;
        if spoken.len() > 1 || turn.speech_only() {
            return Ok(());
        }

        // At most one more line, from the enabled member with the best own material.
        let scored: Vec<(PersonId, f64)> = people
            .persons
            .iter()
            .map(|m| (PersonId::from(m.person.as_str()), m.score))
            .collect();
        let relax = {
            let tier = settings::intensity(&self.db())?;
            self.config.world.pacing.get(tier).interject_relax
        };
        let min = self
            .config
            .agent
            .interject
            .min_confidence
            .unwrap_or(self.ix().params().confidence.high_top1 * relax);
        let status = self.quota_status()?;
        let pick = channel::interjector(
            &self.db(),
            posted.original.channel,
            &addressed,
            &scored,
            min,
            &status,
        )?;
        if let Some(p) = pick.filter(|p| self.has_persona(p.as_str())) {
            // The ordinary interjection is the end of the turn: a hand-off line on it is
            // stripped like any other but starts nothing.
            self.interject(posted.original.channel, &p, "harness.interject")
                .await?;
        }
        Ok(())
    }

    /// Let the queued members answer in turn, each reply's hand-off line appending its
    /// named members after those already waiting. `spoken` holds everyone who replied to
    /// this user message so far: nobody speaks twice, and its length against
    /// `group.collective_max` bounds the round. Each extra reply passes the quota band.
    async fn round(
        &self,
        ch: ChannelId,
        spoken: &mut Vec<PersonId>,
        mut queue: VecDeque<PersonId>,
        first_hand_off: &[String],
    ) -> Result<()> {
        let cap = self.config.agent.group.collective_max as usize;
        let mut handed = self.hand_off_targets(ch, first_hand_off, spoken)?;
        loop {
            for p in handed {
                if !queue.contains(&p) {
                    queue.push_back(p);
                }
            }
            let Some(next) = queue.pop_front() else {
                break;
            };
            if spoken.len() >= cap {
                break;
            }
            if spoken.contains(&next) {
                handed = Vec::new();
                continue;
            }
            if !self.unprompted_allowed()? {
                break;
            }
            let names = self.interject(ch, &next, "harness.chorus").await?;
            spoken.push(next);
            handed = self.hand_off_targets(ch, &names, spoken)?;
        }
        Ok(())
    }

    fn quota_status(&self) -> Result<quota::Status> {
        let conn = self.db();
        let tier = settings::intensity(&conn)?;
        Ok(quota::status(
            &conn,
            tier,
            self.now().ms,
            &self.config.world.quota,
        )?)
    }

    /// Whether the quota band still lets extra turns through; the user's own turn
    /// always proceeds.
    fn unprompted_allowed(&self) -> Result<bool> {
        Ok(quota::decide(&self.quota_status()?, quota::CallKind::Interjection).allowed())
    }

    /// Whether the text holds one of the corpus's collective address words
    /// (`harness.collective`, whitespace separated): it speaks to the whole group.
    fn is_collective(&self, text: &str) -> bool {
        let text = text.to_ascii_lowercase();
        self.corpus
            .wording
            .get("harness.collective")
            .split_whitespace()
            .any(|w| crate::focus::contains(&text, w))
    }

    /// Who replies, in order, when the message speaks to several members; empty when the
    /// plain rule (named, best hit, last speaker) applies. One member named and no
    /// collective word is the common case and costs no extra request, as does a
    /// collective word with nobody named. Otherwise the model is asked once who is
    /// addressed (unless `group.classify` is off, where a collective word alone widens
    /// it); an unusable answer means the plain rule.
    async fn speakers(
        &self,
        posted: &Posted,
        members: &[PersonId],
        named: &[PersonId],
        hits: &[PersonId],
    ) -> Result<Vec<PersonId>> {
        let group = &self.config.agent.group;
        let candidates: Vec<PersonId> = members
            .iter()
            .filter(|p| self.has_persona(p.as_str()))
            .cloned()
            .collect();
        if candidates.len() < 2 || group.collective_max < 2 {
            return Ok(Vec::new());
        }
        let many_named = named.len();
        let collective = self.is_collective(&posted.text);
        let audience = if many_named == 1 && !collective {
            None
        } else if collective && (many_named == 0 || !group.classify) {
            Some(Audience::Everyone)
        } else if group.classify {
            self.audience(
                posted.original.channel,
                posted.message(),
                &posted.text,
                &candidates,
            )
            .await?
        } else {
            None
        };
        let set = match audience {
            Some(Audience::Everyone) => candidates,
            Some(Audience::Some(ids)) => ids,
            None => return Ok(Vec::new()),
        };
        let first = named
            .first()
            .or_else(|| hits.iter().find(|h| set.contains(h)));
        Ok(channel::round(
            &self.db(),
            posted.original.channel,
            first,
            &set,
            group.collective_max,
        )?)
    }

    async fn interject(&self, ch: ChannelId, person: &PersonId, key: &str) -> Result<Vec<String>> {
        let seg = self.current_segment(ch)?;
        let seg = self.admit(ch, seg, person, None).await?;
        let names = self.segment_names(seg)?;
        let name = self.display(person.as_str())?;
        let mut turn = Turn::new(ch, Actor::Person(person.clone()), Shape::Interject);
        // His own matching units: the reason he speaks.
        let last_user = message::history(&self.db(), ch, None, 8)?
            .into_iter()
            .rev()
            .find(|m| m.author == Actor::User);
        let mut lines = vec![self.corpus.wording.fill(key, &names, &[("name", &name)])];
        if let Some(m) = last_user {
            if let Some(material) = self.conversation_material(seg, &mut turn, m.id)? {
                lines.extend(material);
            } else {
                let query = self.retrieval_query(ch, &m.text, Some(m.id))?;
                lines.extend(self.attachment(
                    seg,
                    &mut turn,
                    &query,
                    "",
                    vec![person.0.clone()],
                )?);
            }
        }
        lines.push(self.context_line(seg, None)?);
        self.append_user(
            seg,
            &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
            None,
        )?;
        self.run(&mut turn, 1).await?;
        self.replied(ch, person)?;
        Ok(std::mem::take(&mut turn.hand_off))
    }

    /// A person's line, asked for by the user in a direct chat, posted in a group he is
    /// in. It is his message there, and the others answer as they would a hand-off:
    /// each reply passes the quota band, and `group.collective_max` bounds the round.
    /// Those the line names answer first.
    async fn say_in_group(&self, from: &PersonId, group: ChannelId, words: &str) -> Result<()> {
        self.post_in_group(&Actor::Person(from.clone()), group, words, None)
            .await
            .map(|_| ())
    }

    /// `words` posted in a group by one of its members, a person or the host, and the round
    /// of answers that follows. Returns the posted message, or `None` when the group no
    /// longer takes it (deleted, disabled, the sender not a member).
    async fn post_in_group(
        &self,
        from: &Actor,
        group: ChannelId,
        words: &str,
        reply_to: Option<MessageId>,
    ) -> Result<Option<MessageId>> {
        let _turn = self.lock_channel(group).await;
        let (members, id) = {
            let conn = self.db();
            let ch = channel::get(&conn, group)?;
            if ch.kind != ChannelKind::Group
                || ch.deleted_at.is_some()
                || ch.mode == world::Mode::Disabled
                || !ch.has(from)
            {
                return Ok(None);
            }
            let now = self.now();
            let id = message::append(&conn, group, from, words, None, None, now.ms)?;
            if let Some(r) = reply_to {
                message::set_reply_to(&conn, id, r)?;
            }
            session::touch_channel(&conn, group, now.ms)?;
            let stored = message::get(&conn, id)?;
            let shown = view::message(&conn, &stored, now.offset_min);
            drop(conn);
            self.emit(Event::MessageAdded(MessageAdded { message: shown }));
            let members: Vec<PersonId> = self.corpus.personas.filter(bond::filter_disabled(
                &self.db(),
                ch.persons()
                    .into_iter()
                    .filter(|p| from.person() != Some(p))
                    .collect(),
            )?);
            (members, id)
        };
        let seg = self.ensure_segment(group, Some(id)).await?;
        let (seg, name) = match from.person() {
            Some(p) => (
                self.admit(group, seg, p, Some(id)).await?,
                self.display(p.as_str())?,
            ),
            None => {
                let names = self.segment_names(seg)?;
                if !self.log_has_persona(seg, &names, &self.corpus.host_name)? {
                    self.introduce_host(seg)?;
                }
                (seg, self.corpus.host_name.clone())
            }
        };
        let names = self.segment_names(seg)?;
        let line =
            self.corpus
                .wording
                .fill("harness.said", &names, &[("name", &name), ("text", words)]);
        self.append_user(seg, &line, None)?;
        let mut queue = VecDeque::new();
        for named in [true, false] {
            for p in &members {
                if self.is_named(words, p)? == named && !queue.contains(p) {
                    queue.push_back(p.clone());
                }
            }
        }
        let mut spoken: Vec<PersonId> = from.person().cloned().into_iter().collect();
        self.round(group, &mut spoken, queue, &[]).await?;
        Ok(Some(id))
    }

    /// Send what the host asked to post, one group after another, and give the host its
    /// turn to report where it asked for one. Run with no channel lock held.
    pub(crate) async fn flush_posts(&self) -> Result<()> {
        let posts = std::mem::take(&mut *self.posts.lock().unwrap_or_else(|e| e.into_inner()));
        let mut first = Ok(());
        for post in posts {
            let sent = self.host_post(&post).await;
            if let Err(e) = sent
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }

    async fn host_post(&self, post: &crate::agent::HostPost) -> Result<()> {
        let Some(id) = self
            .post_in_group(&Actor::Host, post.group, &post.text, post.reply_to)
            .await?
        else {
            return Ok(());
        };
        if post.report_back {
            self.report_back(post, id).await?;
        }
        Ok(())
    }

    /// The host's turn in its own channel with what the group said after its post, to tell
    /// the user. A harness turn: it can read and answer but not post again.
    async fn report_back(&self, post: &crate::agent::HostPost, after: MessageId) -> Result<()> {
        let kind = if post.prompted {
            CallKind::UserInitiated
        } else {
            CallKind::Opening
        };
        if self.chat().is_err() || !self.decide(kind)?.allowed() {
            return Ok(());
        }
        let host = channel::host(&self.db())?;
        let _turn = self.lock_channel(host).await;
        let seg = self.ensure_segment(host, None).await?;
        let names = self.segment_names(seg)?;
        let mut said = Vec::new();
        for m in message::since(&self.db(), post.group, Some(after))? {
            let Some(p) = m.author.person() else { continue };
            let text = names.sub(m.text.trim());
            said.push(self.corpus.wording.fill(
                "harness.report_back.line",
                &names,
                &[("name", &self.display(p.as_str())?), ("text", &text)],
            ));
        }
        let id = post.group.to_string();
        let mut lines = if said.is_empty() {
            vec![
                self.corpus
                    .wording
                    .fill("harness.report_back.none", &names, &[("id", &id)]),
            ]
        } else {
            let mut kept: String = said.join("\n");
            if kept.chars().count() > REPORT_CHARS {
                kept = kept.chars().take(REPORT_CHARS).collect();
            }
            vec![self.corpus.wording.fill(
                "harness.report_back",
                &names,
                &[("id", &id), ("lines", &kept)],
            )]
        };
        lines.push(self.context_line(seg, None)?);
        self.append_user(
            seg,
            &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
            None,
        )?;
        let mut turn = Turn::new(host, Actor::Host, Shape::Host);
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await
    }

    // ---- channels and modes ----

    /// The direct channel with a person, created on first use. Nobody without a persona
    /// and nobody disabled gets one.
    pub fn open_direct(&self, person: &PersonId) -> Result<ChannelId> {
        let conn = self.db();
        self.available(&conn, person)?;
        Ok(channel::direct(&conn, person)?)
    }

    /// A group the user starts; every member must be someone who can talk.
    pub fn create_group(&self, members: &[PersonId], topic: Option<&str>) -> Result<ChannelId> {
        let conn = self.db();
        for m in members {
            self.available(&conn, m)?;
        }
        let id = channel::create_group(&conn, members, topic, world::Origin::User)?;
        drop(conn);
        self.changed(vec![WorldChange::Channel {
            id: view::channel_id(id),
        }]);
        Ok(id)
    }

    /// The first line of a group made for a purpose: the host says why it exists and who
    /// suggested it (`by`, or the host itself). Fixed wording, no model call.
    pub fn group_opening(&self, ch: ChannelId, by: Option<&PersonId>, purpose: &str) -> Result<()> {
        let name = self.proposer(by)?;
        let names = self.names()?;
        let text = self.corpus.wording.fill(
            "harness.group_purpose",
            &names,
            &[("name", &name), ("purpose", purpose)],
        );
        let now = self.now();
        let conn = self.db();
        // The host is in the group only for as long as it takes to write the line; it
        // stays a member only if it already was, or the user invites it.
        let was_in = channel::get(&conn, ch)?.has(&Actor::Host);
        channel::add_participant(&conn, ch, &Actor::Host)?;
        let id = message::append(&conn, ch, &Actor::Host, &text, None, None, now.ms);
        if !was_in {
            channel::remove_host(&conn, ch)?;
        }
        let id = id?;
        let stored = message::get(&conn, id)?;
        let shown = view::message(&conn, &stored, now.offset_min);
        drop(conn);
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(())
    }

    /// The user took a person found for `topic`: the person's log gets the reason, so they
    /// know why they were found, and the user sees the same line as a service line. Nothing
    /// is asked of the model; the person answers when the user writes.
    pub async fn found_opening(
        &self,
        ch: ChannelId,
        by: Option<&PersonId>,
        topic: &str,
    ) -> Result<()> {
        // No subject (a named person was offered): there is no reason to pass on.
        if topic.trim().is_empty() {
            return Ok(());
        }
        let name = self.proposer(by)?;
        let seg = self.ensure_segment(ch, None).await?;
        let names = self.segment_names(seg)?;
        let text = self.corpus.wording.fill(
            "harness.found_for",
            &names,
            &[("name", &name), ("topic", topic)],
        );
        let said = message::history(&self.db(), ch, None, 50)?
            .iter()
            .any(|m| m.author == Actor::User && m.text == text);
        if said {
            return Ok(());
        }
        let meta = projection::meta::MessageMeta {
            service: true,
            ..projection::meta::MessageMeta::default()
        };
        let now = self.now();
        self.append_user(seg, &text, None)?;
        let conn = self.db();
        let attachment =
            serde_json::to_value(&meta).map_err(|e| world::Error::Invalid(e.to_string()))?;
        let id = message::append(
            &conn,
            ch,
            &Actor::User,
            &text,
            None,
            Some(&attachment),
            now.ms,
        )?;
        let stored = message::get(&conn, id)?;
        let shown = view::message(&conn, &stored, now.offset_min);
        drop(conn);
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(())
    }

    /// Who suggested something, by name: a person, or the host when `by` is none.
    fn proposer(&self, by: Option<&PersonId>) -> Result<String> {
        match by {
            Some(p) => self.display(p.as_str()),
            None => Ok(self.corpus.host_name.clone()),
        }
    }

    /// Change a person's or a group's mode, as the user. Enabling someone without a
    /// persona is refused.
    pub fn set_mode(&self, target: &api::types::Target, mode: api::types::Mode) -> Result<()> {
        let m = view::world_mode(mode);
        match target {
            api::types::Target::Person { id } => {
                self.set_person_mode(&PersonId(id.0.clone()), m)?;
            }
            api::types::Target::Channel { id } => {
                let ch =
                    id.0.parse::<i64>()
                        .map(ChannelId)
                        .map_err(|_| Error::Invalid(format!("channel `{}`", id.0)))?;
                channel::set_mode(&self.db(), ch, m)?;
            }
        }
        self.emit(Event::ModeChanged(api::events::ModeChanged {
            target: target.clone(),
            mode,
        }));
        Ok(())
    }

    // ---- wrap-up ----

    /// The conversation in a channel ended: close its sessions and wrap it up.
    pub async fn wrapup(&self, ch: ChannelId) -> Result<()> {
        let _turn = self.lock_channel(ch).await;
        session::close_channel(&self.db(), ch, self.now().ms)?;
        self.run_wrapup(ch, false).await?;
        Ok(())
    }

    /// Use a forced native call where supported, an automatic call on the
    /// Messages protocol, or a JSON document otherwise. Rollover also asks for
    /// a summary. Skip host logs, stale memories and empty conversations.
    pub(crate) async fn run_wrapup(&self, ch: ChannelId, summary: bool) -> Result<Option<Summary>> {
        let kind = self.log_kind(&self.db(), ch)?;
        if kind == LogKind::Host {
            return Ok(None);
        }
        let (role, target) = self.role_for(kind)?;
        let choice = target.requested_tool("wrapup");
        let structured = role.model.emulated_tools() || choice.is_none();
        let choice = choice.unwrap_or(model::ToolChoice::Auto);
        let current = world::log::current_id(&self.db(), ch)?;
        let seg = match current {
            Some(seg) if world::log::span(&self.db(), seg)?.is_some() => seg,
            // An open session can end after a restart. Rebuild its visible
            // transcript without running a second wrap-up on a fresh rollover.
            None if !summary && !message::context_history(&self.db(), ch, None, 1)?.is_empty() => {
                self.open_without_log(ch, None)?
            }
            _ => return Ok(None),
        };
        if self.revoked_context(seg)? {
            return Ok(None);
        }
        if !self.decide(CallKind::UserInitiated)?.allowed() {
            self.note_wrapup(ch, "wrapup skipped", "the quota is used up");
            return Ok(None);
        }
        let Some(author) = self.wrapup_author(ch)? else {
            self.note_wrapup(ch, "wrapup skipped", "nobody to write it");
            return Ok(None);
        };
        let names = self.segment_names(seg)?;
        // The full instruction is said once to a segment; a later wrap-up of the same
        // segment points back at it and keeps only what differs.
        let key = match (summary, self.wrapup_asked(seg, &names)?) {
            (true, false) => "harness.wrapup.summary",
            (false, false) => "harness.wrapup",
            (true, true) => "harness.wrapup.again.summary",
            (false, true) => "harness.wrapup.again",
        };
        let mut line = self.corpus.wording.fill(key, &names, &[]);
        if let Some(proposal) = self.recent_proposal(seg, ch, names.user())? {
            line = format!("{line}\n\n{proposal}");
        }
        if let Some(known) = self.wrapup_known(seg, ch, &author, &names)? {
            line = format!("{line}\n\n{known}");
        }
        let offered = fact::review_plans(&self.db(), ch, &author, self.config.world.wrapup.plans)?;
        if !offered.is_empty() {
            let plans = self.wrapup_plans(&offered, &names);
            line = format!("{line}\n\n{plans}");
        }
        if structured {
            // The endpoint may not enforce the response schema, so the request text
            // shows the shape itself, built from the schema.
            let tools = &self.corpus.shared_tools;
            if let Some(t) = tools.iter().find(|t| t.name == "wrapup") {
                let shape = wrapup_json::example(&t.parameters);
                let shape =
                    self.corpus
                        .wording
                        .fill("harness.wrapup.shape", &names, &[("shape", &shape)]);
                line = format!("{line}\n\n{shape}");
            }
        }
        // Where the wrap-up leaves the segment going on, its request and answer are cut
        // off again afterwards: a later turn that saw its own last words as a JSON
        // document wrote one (the owner's openings that came back as the wrap-up).
        let bytes = request::to_bytes(&request::user(&line, None));
        let first = world::log::append(
            &self.db(),
            seg,
            world::log::Role::User,
            &bytes,
            self.now().ms,
        )?;
        let done: Result<Option<Summary>> = async {
            let mut turn = Turn::new(ch, Actor::Person(author.clone()), Shape::Wrapup);
            turn.wrapup = true;
            let reply = self.call(&mut turn, choice).await?;
            let mut results = Vec::new();
            for (id, name, args) in reply.tool_calls() {
                let output = self.dispatch(&mut turn, name, args).await?;
                results.push(request::tool_result_part(id, output));
            }
            if !results.is_empty() {
                self.append(seg, &request::tool_results(results))?;
            }
            let Some(mut args) = turn.wrapped else {
                self.note_wrapup(ch, "wrapup without a call", &reply.text());
                return Ok(None);
            };
            // A promise may have been added or edited while the model was responding.
            args.plans
                .retain(|report| offered.iter().any(|plan| plan.id == report.id));
            wrapup_json::keep_undated(&mut args, self.now(), self.corpus.year_offset);
            if let Some(hurt) = &args.hurt
                && !self.user_said_in(ch, seg, hurt.quote.trim())?
            {
                args.hurt = None;
            }
            let outcome = world::wrapup::apply(
                &self.db(),
                ch,
                &Actor::Person(author.clone()),
                &args,
                self.now(),
                &self.config.world.wrapup,
                &self.config.world.trust,
            )?;
            let mut changes: Vec<WorldChange> = outcome
                .facts
                .iter()
                .chain(&outcome.settled)
                .chain(&outcome.hurt)
                .map(|f| WorldChange::Fact {
                    id: view::fact_id(*f),
                })
                .collect();
            if outcome.hurt.is_some() {
                changes.push(WorldChange::Trust {
                    person: view::person_id(&author),
                });
            }
            if outcome.facts.is_empty() && outcome.hurt.is_none() && outcome.settled.is_empty() {
                self.note_wrapup(
                    ch,
                    "wrapup wrote nothing",
                    &format!("{:?}", outcome.skipped),
                );
            }
            self.changed(changes);
            Ok(if summary { outcome.summary } else { None })
        }
        .await;
        if !summary || done.is_err() {
            world::log::truncate(&self.db(), seg, first)?;
        }
        done
    }

    /// A memory, tool output, quoted reply or past segment cannot be the evidence
    /// for a new injury. Match a persisted original and its tag in this segment.
    fn user_said_in(&self, ch: ChannelId, seg: world::SegmentId, quote: &str) -> Result<bool> {
        let log = self.log(seg)?;
        let recent = message::history(&self.db(), ch, None, 128)?;
        Ok(!quote.is_empty()
            && recent
                .iter()
                .filter(|m| original_user(m) && m.text.contains(quote))
                .any(|m| log.contains_user_message(m)))
    }

    /// The memories the author already holds in this channel (the latest few, the open
    /// plans apart: they are listed on their own), listed after the wrap-up line so a repeat
    /// can be left out. Added at the end of the
    /// request, so the cached prefix is unchanged.
    fn wrapup_known(
        &self,
        seg: world::SegmentId,
        ch: ChannelId,
        author: &PersonId,
        names: &Names,
    ) -> Result<Option<String>> {
        let conn = self.db();
        let mut known: Vec<_> = world::fact::visible_to(&conn, Some(author), ch)?
            .into_iter()
            .filter(|f| f.kind != world::types::FactKind::Hurt && !world::fact::is_open(f))
            .collect();
        let keep = WRAPUP_KNOWN_MAX;
        if known.len() > keep {
            known.drain(..known.len() - keep);
        }
        // Bound the recency window before omitting notes already in the prefix.
        if !known.is_empty() {
            let prefix = world::log::get(&conn, seg)?.prefix_c;
            let text = String::from_utf8_lossy(&prefix);
            let shown: HashSet<_> = request::full_ids(&text).collect();
            known.retain(|f| !shown.contains(assemble::memory_id(f).as_str()));
        }
        if known.is_empty() {
            return Ok(None);
        }
        let list: Vec<String> = known
            .iter()
            .map(|f| format!("- {}", names.sub(f.text.trim())))
            .collect();
        Ok(Some(self.corpus.wording.fill(
            "harness.wrapup.known",
            names,
            &[("list", &list.join("\n"))],
        )))
    }

    /// List exactly the promises eligible for settlement in this conversation.
    fn wrapup_plans(&self, open: &[fact::Fact], names: &Names) -> String {
        let w = &self.corpus.wording;
        let list: Vec<String> = open
            .iter()
            .map(|f| {
                let owner = match f.owner.unwrap_or(world::Owner::Both) {
                    world::Owner::User => w.fill("harness.plan.owner.user", names, &[]),
                    world::Owner::Person => w.fill("harness.plan.owner.person", names, &[]),
                    world::Owner::Both => w.fill("harness.plan.owner.both", names, &[]),
                };
                let due = f.due.map_or_else(String::new, |ms| self.day_label(ms));
                w.fill(
                    "harness.wrapup.plan",
                    names,
                    &[
                        ("id", &f.id.0.to_string()),
                        ("text", &names.sub(f.text.trim())),
                        ("due", &due),
                        ("owner", &owner),
                    ],
                )
            })
            .collect();
        w.fill("harness.wrapup.plans", names, &[("list", &list.join("\n"))])
    }

    /// Whether the segment already carries a full wrap-up instruction.
    fn wrapup_asked(&self, seg: world::SegmentId, names: &Names) -> Result<bool> {
        let heads = self.wrapup_heads(&["harness.wrapup", "harness.wrapup.summary"], names);
        let log = self.log(seg)?;
        Ok(log
            .items
            .iter()
            .flat_map(request::harness_texts)
            .any(|t| heads.iter().any(|h| t.starts_with(h.as_str()))))
    }

    /// Whether a log entry is a request for a wrap-up, in any of its wordings: what an
    /// older build left at the end of a segment is not a question anyone asked.
    pub(crate) fn is_wrapup_request(&self, seg: world::SegmentId, bytes: &[u8]) -> Result<bool> {
        let names = self.segment_names(seg)?;
        let heads = self.wrapup_heads(
            &[
                "harness.wrapup",
                "harness.wrapup.summary",
                "harness.wrapup.again",
                "harness.wrapup.again.summary",
            ],
            &names,
        );
        Ok(request::parse(bytes).is_some_and(|m| {
            request::harness_texts(&m).any(|t| heads.iter().any(|h| t.starts_with(h.as_str())))
        }))
    }

    /// The opening words of the named wrap-up instructions, as the log carries them.
    fn wrapup_heads(&self, keys: &[&str], names: &Names) -> Vec<String> {
        let w = &self.corpus.wording;
        keys.iter()
            .map(|k| {
                w.fill(k, names, &[])
                    .chars()
                    .take(WRAPUP_HEAD)
                    .collect::<String>()
            })
            .filter(|h| !h.is_empty())
            .collect()
    }

    /// One line in the diagnostics log about a wrap-up that wrote no memory.
    pub(crate) fn note_wrapup(&self, ch: ChannelId, what: &str, text: &str) {
        let channel = ch.to_string();
        diag::record(
            &self.config.logs,
            self.now().ms,
            &[("what", what), ("channel", &channel)],
            text,
        );
    }

    /// Whose session runs the wrap-up: the owner of a direct channel, the last person
    /// who spoke in a group.
    fn wrapup_author(&self, ch: ChannelId) -> Result<Option<PersonId>> {
        let conn = self.db();
        let c = channel::get(&conn, ch)?;
        if let Some(p) = c.person() {
            return Ok(Some(p.clone()).filter(|p| self.has_persona(p.as_str())));
        }
        let members = c.persons();
        for m in message::history(&conn, ch, None, 64)?.into_iter().rev() {
            if let Actor::Person(p) = m.author
                && members.contains(&p)
                && self.has_persona(p.as_str())
            {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    // ---- rename ----

    /// The user's name or bio changed: every channel with a log rolls over, so no segment
    /// keeps talking about the user under the old name or words. A log with nothing appended yet is
    /// simply replaced.
    pub async fn on_rename(&self) -> Result<()> {
        let channels = world::log::channels(&self.db())?;
        for ch in channels {
            // One channel at a time: each roll waits for that channel's turn only.
            let _turn = self.lock_channel(ch).await;
            let Some(seg) = world::log::current(&self.db(), ch)? else {
                continue;
            };
            let names = self.names_now(&self.db())?;
            let stale = request::Shape::parse(&seg.shape).is_none_or(|s| !s.knows(&names));
            if !stale {
                continue;
            }
            if world::log::span(&self.db(), seg.id)?.is_none() {
                self.open_segment(ch, None, None)?;
            } else {
                self.roll(ch, None).await?;
            }
        }
        Ok(())
    }

    // ---- away ----

    /// Whether the user is away: every start of unprompted work asks this first (the
    /// seed plan and the host's line in `world` ask the same through `world::away`).
    fn away(&self) -> Result<bool> {
        Ok(world::away::is_away(&self.db())?)
    }

    /// Turn away mode off (`by_message`: the user wrote). The slots that passed are spent,
    /// and what fell due meanwhile is said once in one fixed line of the host's, with no
    /// model call. Returns whether it was on.
    pub fn end_away(&self, by_message: bool) -> Result<bool> {
        let said = {
            let conn = self.db();
            let now = self.now();
            world::atomic(&conn, |c| world::away::end(c, now, &self.config.world))?
        };
        let Some(said) = said else { return Ok(false) };
        if !said.is_empty() {
            self.host_line("host.away_back", &[("items", &said.join("; "))])?;
            self.changed(vec![WorldChange::Digest]);
        }
        self.emit(Event::AwayChanged(AwayChanged {
            away: false,
            by_message,
        }));
        Ok(true)
    }

    // ---- presence ----

    /// The user opened the app (`opened`) or came back from idle. Computes the digest,
    /// runs the calls `world` plans (wrap-ups of conversations that ended while idle,
    /// the host's one line, at most one opening) and returns the digest at once if the
    /// moment is not a presence occasion.
    pub async fn presence(&self, opened: bool) -> Result<PresenceOutcome> {
        let out = self.presence_inner(opened).await;
        let posts = self.flush_posts().await;
        let out = out?;
        posts?;
        Ok(out)
    }

    async fn presence_inner(&self, opened: bool) -> Result<PresenceOutcome> {
        let now = self.now();
        // The very first open: the host's pre-written welcome, no model call, so it is
        // instant, free and the same with or without an endpoint.
        if opened && self.host_never_spoke()? {
            self.host_line(&format!("host.intro.{}", self.config.frontend.key()), &[])?;
            return Ok(PresenceOutcome {
                digest: self.world_digest(now)?,
                host_spoke: true,
                opened: None,
            });
        }
        let not_a_return = |me: &Self| -> Result<Option<PresenceOutcome>> {
            if world::presence::is_return(&me.db(), now.ms, opened, &me.config.world)? {
                return Ok(None);
            }
            Ok(Some(PresenceOutcome {
                digest: me.world_digest(now)?,
                host_spoke: false,
                opened: None,
            }))
        };
        // The digest alone never waits behind a model call.
        if let Some(out) = not_a_return(self)? {
            return Ok(out);
        }
        let _plan = self.planner.lock().await;
        if let Some(out) = not_a_return(self)? {
            return Ok(out);
        }
        // The user's return plans the daily seeds; the tick waits one interval after it.
        *self.daily_planned.lock().unwrap_or_else(|e| e.into_inner()) = Some(now.ms);
        let words = self.words_hits(now)?;
        let birthdays = self.birthdays()?;
        let topic = TopicHits { agent: self };
        let planned = {
            let conn = self.db();
            let tier = settings::intensity(&conn)?;
            world::presence::on_presence(
                &conn,
                now,
                tier,
                &self.config.world,
                &birthdays,
                &words,
                &topic,
            )?
        };
        let has_endpoint = self.chat().is_ok();
        let mut out = PresenceOutcome {
            digest: self.persona_digest(planned.digest.clone()),
            host_spoke: false,
            opened: None,
        };
        if !has_endpoint {
            return Ok(out);
        }
        for call in planned.calls {
            match call {
                Call::Wrapup { channel } => {
                    self.wrapup_ended(channel).await?;
                }
                Call::HostLine(d) => {
                    let d = self.persona_digest(d);
                    if !d.is_empty() {
                        out.host_spoke = self.host_harness(&d).await?;
                        // Announced once the host has had its turn, whether or not it
                        // chose to say anything: it is not asked again for the same news.
                        let conn = self.db();
                        world::presence::mark_announced(
                            &conn,
                            &planned.digest,
                            &d,
                            now.local_date(),
                        )?;
                    }
                }
                Call::Opening(o) => {
                    if self.opening(&o).await? {
                        out.opened = Some((o.person.clone(), o.channel));
                    }
                }
            }
        }
        Ok(out)
    }

    /// The host's own reminders that fell due: the host takes a turn in its own channel
    /// with the reminder, does what it says and tells the user. Held through the quiet
    /// hours and while the quota band is shut, like any unprompted speech; a channel in the
    /// middle of a turn waits for the next tick.
    async fn host_reminders(&self) -> Result<()> {
        if self.chat().is_err() || self.away()? {
            return Ok(());
        }
        let now = self.now();
        let due: Vec<_> = {
            let conn = self.db();
            fact::lapse_overdue(&conn, now.ms, self.config.world.seed.lapse_ms())?;
            fact::lapse_stale(&conn, now.ms, self.config.world.seed.stay_ms())?;
            fact::due_plans(&conn, now.ms)?
                .into_iter()
                .filter(|f| f.author == Actor::Host)
                .collect()
        };
        for f in due {
            let held = {
                let conn = self.db();
                settings::quiet_hours(&conn, &self.config.world.seed)?
                    .is_some_and(|q| world::clock::in_quiet_hours(&q, now))
            };
            if held || !self.decide(CallKind::Opening)?.allowed() {
                return Ok(());
            }
            let ch = channel::host(&self.db())?;
            let Some(guard) = self.try_lock_channel(ch) else {
                return Ok(());
            };
            // Marked first: a reminder is acted on once, and a failure says so below.
            fact::mark_delivered(&self.db(), f.id)?;
            let ran = self.remind(ch, &f.text).await;
            drop(guard);
            let outcome = if ran.is_ok() {
                world::Outcome::Done
            } else {
                world::Outcome::Lapsed
            };
            fact::close(&self.db(), f.id, outcome)?;
            if let Err(e) = ran {
                self.host_line("host.reminder_failed", &[("text", &f.text)])?;
                drop(e);
            }
            self.changed(vec![WorldChange::Digest]);
        }
        Ok(())
    }

    /// One reminder's turn. Nothing is said in the host's channel when the host had
    /// nothing to say and nothing is on its way back from a group.
    async fn remind(&self, ch: ChannelId, text: &str) -> Result<()> {
        let seg = self.ensure_segment(ch, None).await?;
        let names = self.segment_names(seg)?;
        let lines = [
            self.corpus
                .wording
                .fill("harness.reminder", &names, &[("text", text)]),
            self.context_line(seg, None)?,
        ];
        self.append_user(
            seg,
            &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
            None,
        )?;
        let mut turn = Turn::new(ch, Actor::Host, Shape::Host);
        turn.reminder = true;
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await?;
        let reporting = self
            .posts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p.report_back);
        if turn.message.is_none() && !reporting {
            self.host_line("host.reminder_done", &[("text", text)])?;
        }
        Ok(())
    }

    /// Event seeds outside presence (a plan fell due):
    /// at most one opening, within every limit.
    pub async fn on_event(&self) -> Result<Option<(PersonId, ChannelId)>> {
        let _plan = self.planner.lock().await;
        if self.chat().is_err() {
            return Ok(None);
        }
        let now = self.now();
        let topic = TopicHits { agent: self };
        let planned = {
            let conn = self.db();
            let tier = settings::intensity(&conn)?;
            let status = quota::status(&conn, tier, now.ms, &self.config.world.quota)?;
            let pace = self.config.world.pacing.get(tier);
            let limits = seed::Limits {
                seed: &self.config.world.seed,
                pace: &pace,
                session: &self.config.world.session,
                quota: &status,
            };
            seed::plan(&conn, &seed::Occasion::Event, now, &limits, &topic)?
        };
        if let seed::Planned::Open(o) = planned
            && self.opening(&o).await?
        {
            return Ok(Some((o.person, o.channel)));
        }
        Ok(None)
    }

    fn host_never_spoke(&self) -> Result<bool> {
        let conn = self.db();
        let host = channel::host(&conn)?;
        Ok(message::last(&conn, host)?.is_none())
    }

    /// The digest, disabled people and people without a persona left out.
    pub fn world_digest(&self, now: world::clock::Now) -> Result<Digest> {
        let birthdays = self.birthdays()?;
        let d = world::presence::digest(&self.db(), now, &birthdays)?;
        Ok(self.persona_digest(d))
    }

    fn persona_digest(&self, mut d: Digest) -> Digest {
        d.items.retain(|w| self.has_persona(w.person.as_str()));
        d
    }

    /// The periodic step while the app runs: conversations idle past
    /// `session.idle_timeout` are wrapped up, then due event seeds (a commitment) may
    /// open. With the user `present` (the window shown, the terminal in use) the day's
    /// daily event may be made. Call it every minute or so; it makes no call when nothing
    /// is due.
    pub async fn tick(&self, present: bool) -> Result<Option<(PersonId, ChannelId)>> {
        let out = self.tick_inner(present).await;
        let posts = self.flush_posts().await;
        let out = out?;
        posts?;
        Ok(out)
    }

    async fn tick_inner(&self, present: bool) -> Result<Option<(PersonId, ChannelId)>> {
        let ended = {
            let now = self.now().ms;
            let conn = self.db();
            // A channel with a flow in progress is not idle, however long the flow takes.
            for ch in self.busy_channels() {
                session::touch_channel(&conn, ch, now)?;
            }
            session::expire_idle(&conn, now, &self.config.world.session)?
        };
        if self.chat().is_ok() {
            for ch in &ended {
                self.wrapup_ended(*ch).await?;
            }
        }
        self.host_reminders().await?;
        let mut opened = self.on_event().await?;
        if present && self.chat().is_ok() && opened.is_none() {
            opened = self.on_daily().await?;
        }
        if !ended.is_empty() {
            self.changed(vec![WorldChange::Digest]);
        }
        Ok(opened)
    }

    /// The daily seeds outside the user's returns, while he is about but not in a
    /// conversation: at most one opening, planned at most every `interval_min` of the tier
    /// minutes, within every limit.
    pub async fn on_daily(&self) -> Result<Option<(PersonId, ChannelId)>> {
        let _plan = self.planner.lock().await;
        if self.chat().is_err() {
            return Ok(None);
        }
        let now = self.now();
        // The moments that hold every opening back are checked first, and cost nothing.
        let held = {
            let conn = self.db();
            let tier = settings::intensity(&conn)?;
            let status = quota::status(&conn, tier, now.ms, &self.config.world.quota)?;
            status.band != Band::Open
                || world::away::is_away(&conn)?
                || settings::quiet_hours(&conn, &self.config.world.seed)?
                    .is_some_and(|q| world::clock::in_quiet_hours(&q, now))
                || seed::in_conversation(&conn, now.ms, &self.config.world.session)?
        };
        if held {
            return Ok(None);
        }
        {
            let mut last = self.daily_planned.lock().unwrap_or_else(|e| e.into_inner());
            let tier = settings::intensity(&self.db())?;
            let pace = self.config.world.pacing.get(tier);
            let wait = i64::from(pace.interval_min) * world::clock::MINUTE_MS;
            if last.is_some_and(|t| now.ms - t < wait) {
                return Ok(None);
            }
            *last = Some(now.ms);
        }
        let words = self.words_hits(now)?;
        let topic = TopicHits { agent: self };
        let planned = {
            let conn = self.db();
            let tier = settings::intensity(&conn)?;
            let status = quota::status(&conn, tier, now.ms, &self.config.world.quota)?;
            let pace = self.config.world.pacing.get(tier);
            let limits = seed::Limits {
                seed: &self.config.world.seed,
                pace: &pace,
                session: &self.config.world.session,
                quota: &status,
            };
            seed::plan(
                &conn,
                &seed::Occasion::Presence { words: &words },
                now,
                &limits,
                &topic,
            )?
        };
        if let seed::Planned::Open(o) = planned
            && self.opening(&o).await?
        {
            return Ok(Some((o.person, o.channel)));
        }
        Ok(None)
    }

    /// Wrap up a conversation that ended on its own (idle). Its channel may have been
    /// written to since it was found ended: then the conversation is alive again and
    /// the wrap-up is left for its own end.
    async fn wrapup_ended(&self, ch: ChannelId) -> Result<()> {
        let _turn = self.lock_channel(ch).await;
        if session::open_sessions(&self.db())?
            .iter()
            .any(|s| s.channel == ch)
        {
            return Ok(());
        }
        // The conversation is already closed, so a failure here would not be tried again;
        // it is logged and the other conversations still get their wrap-up.
        if let Err(e) = self.run_wrapup(ch, false).await {
            self.note_wrapup(ch, "wrapup failed", &e.to_string());
        }
        Ok(())
    }

    pub(crate) fn birthdays(&self) -> Result<Vec<(PersonId, MonthDay)>> {
        Ok(self
            .ix()
            .folio()
            .persons()?
            .into_iter()
            .filter(|p| self.has_persona(&p.person_id))
            .filter_map(|p| {
                let day = MonthDay::parse(p.birthday.as_deref()?)?;
                Some((PersonId(p.person_id), day))
            })
            .collect())
    }

    /// The user's recent words that hit an enabled person's own units today.
    fn words_hits(&self, now: world::clock::Now) -> Result<Vec<WordsHit>> {
        let enabled = self.corpus.personas.filter(bond::enabled(&self.db())?);
        let since = now.local_day_start();
        let mut out = Vec::new();
        for p in enabled {
            let msgs = message::user_words_seen_by(&self.db(), &p, since, 3)?;
            for m in msgs {
                let people =
                    self.ix()
                        .find_people(&m.text, Some(std::slice::from_ref(&p.0)), 1, &[])?;
                if let Some(hit) = people
                    .persons
                    .first()
                    .filter(|h| h.level == index::Level::High)
                {
                    out.push(WordsHit {
                        person: p.clone(),
                        message: m.id,
                        material: vec![hit.reason.id.clone()],
                    });
                    break;
                }
            }
        }
        Ok(out)
    }

    /// A harness turn in the host's own log: the digest line. It may read before it
    /// writes; nothing here was asked for by the user.
    async fn host_harness(&self, digest: &Digest) -> Result<bool> {
        let ch = channel::host(&self.db())?;
        let _turn = self.lock_channel(ch).await;
        let seg = self.ensure_segment(ch, None).await?;
        let names = self.segment_names(seg)?;
        let mut lines = vec![self.digest_text(digest, &names)?];
        lines.push(self.context_line(seg, None)?);
        self.append_user(
            seg,
            &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
            None,
        )?;
        // Room to call a tool and then write the line.
        let mut turn = Turn::new(ch, Actor::Host, Shape::Host);
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await?;
        Ok(turn.message.is_some())
    }

    /// The digest as the host reads it.
    pub(crate) fn digest_text(&self, d: &Digest, names: &Names) -> Result<String> {
        let w = &self.corpus.wording;
        if d.is_empty() {
            return Ok(w.fill("harness.digest.none", names, &[]));
        }
        let mut lines = vec![w.fill("harness.digest", names, &[])];
        for item in &d.items {
            let name = self.display(item.person.as_str())?;
            let n = [("name", name.as_str())];
            lines.push(match &item.activity {
                Activity::Messaged { .. } => w.fill("harness.digest.messaged", names, &n),
                Activity::PlanDue { text, .. } => w.fill(
                    "harness.digest.plan_due",
                    names,
                    &[("name", &name), ("text", text)],
                ),
                Activity::CameBy { .. } => w.fill("harness.digest.came_by", names, &n),
                Activity::Birthday => w.fill("harness.digest.birthday", names, &n),
            });
        }
        Ok(lines.join("\n"))
    }

    /// Run a planned opening. Returns whether he spoke (the seed is then used). A line he
    /// was to post in a group for a promise goes out once his own chat is free.
    async fn opening(&self, o: &Opening) -> Result<bool> {
        let (spoke, said) = self.opening_turn(o).await?;
        if let Some((person, group, words)) = said {
            self.say_in_group(&person, group, &words).await?;
        }
        Ok(spoke)
    }

    async fn opening_turn(&self, o: &Opening) -> Result<(bool, Said)> {
        let none = |spoke| Ok((spoke, None));
        if !self.has_persona(o.person.as_str()) || !self.decide(CallKind::Opening)?.allowed() {
            return none(false);
        }
        // A channel in the middle of a turn is not interrupted: the seed stays queued and
        // is planned again at the next occasion.
        let Some(_turn) = self.try_lock_channel(o.channel) else {
            return none(false);
        };
        let seg = self.ensure_segment(o.channel, None).await?;
        let mut turn = Turn::new(o.channel, Actor::Person(o.person.clone()), Shape::Opening);
        if !self.append_opening(seg, &mut turn, o)? {
            return none(false);
        }
        self.run(&mut turn, self.config.agent.turn_loop.max_steps)
            .await?;
        let Some(msg) = turn.message else {
            return none(false);
        };
        let now = self.now();
        seed::delivered(&self.db(), o, msg, now.ms)?;
        if settings::notifications(&self.db())? {
            let text = message::get(&self.db(), msg)?.text;
            self.emit(Event::Notification(Notification {
                person: view::person_id(&o.person),
                channel: view::channel_id(o.channel),
                message: view::message_id(msg),
                text,
            }));
        }
        self.changed(vec![WorldChange::Digest]);
        Ok((
            true,
            turn.say
                .take()
                .map(|(group, words)| (o.person.clone(), group, words)),
        ))
    }

    /// Assemble from the current pack and recheck visibility on every
    /// replay. This never delivers the seed or opens a second session.
    pub(crate) fn append_opening(
        &self,
        seg: world::SegmentId,
        turn: &mut Turn,
        o: &Opening,
    ) -> Result<bool> {
        let names = self.segment_names(seg)?;
        let name = self.display(o.person.as_str())?;
        let w = &self.corpus.wording;
        let mut lines = vec![w.fill("harness.opening", &names, &[("name", &name)])];
        let fact_text = match o.fact {
            Some(f) if self.readers_may_see(o.channel, &o.person, f)? => {
                Some(fact::get(&self.db(), f)?.text)
            }
            Some(_) => return Ok(false),
            None => None,
        };
        let words_text = match &o.kind {
            SeedKind::Words(_) => {
                let Some(text) = seed::opening_words(&self.db(), o)? else {
                    return Ok(false);
                };
                Some(text)
            }
            _ => None,
        };
        let detail = |key: &str, text: Option<&String>| -> Option<String> {
            text.map(|t| w.fill(key, &names, &[("name", &name), ("text", t)]))
        };
        let line = match &o.kind {
            SeedKind::Plan(_) => detail("harness.opening.plan", fact_text.as_ref()),
            SeedKind::Memory(_) => detail("harness.opening.memory", fact_text.as_ref()),
            SeedKind::Words(_) => detail("harness.opening.words", words_text.as_ref()),
            SeedKind::Birthday(_) => Some(w.fill("harness.opening.birthday", &names, &[])),
            SeedKind::Visit(..) => Some(w.fill("harness.opening.visit", &names, &[])),
        };
        lines.extend(line);
        let units: Vec<folio::Unit> = {
            let ix = self.ix();
            let mut found = Vec::new();
            for id in &o.material {
                found.extend(ix.folio().unit_by_id(id)?);
            }
            found
        };
        turn.promise = matches!(o.kind, SeedKind::Plan(_));
        if !units.is_empty() {
            let mut seen: HashSet<String> = self.seen(seg)?;
            let m = assemble::units(&self.ctx(&names), &units, &mut seen);
            turn.shown.extend(m.shown);
            lines.push(m.text);
        }
        lines.push(self.context_line(seg, None)?);
        self.append_user(
            seg,
            &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
            None,
        )?;
        Ok(true)
    }

    /// Whether everyone who reads the channel's log may recall a fact.
    fn readers_may_see(&self, ch: ChannelId, speaker: &PersonId, f: world::FactId) -> Result<bool> {
        let conn = self.db();
        Ok(fact::visible_to(&conn, Some(speaker), ch)?
            .iter()
            .any(|x| x.id == f))
    }

    /// A timestamp at the user's offset.
    pub fn timestamp(&self, ms: i64) -> api::types::Timestamp {
        timestamp(ms, self.now().offset_min)
    }

    /// The quota band now.
    pub fn band(&self) -> Result<Band> {
        let now = self.now();
        let conn = self.db();
        let tier = settings::intensity(&conn)?;
        Ok(quota::status(&conn, tier, now.ms, &self.config.world.quota)?.band)
    }
}

/// "Does a group's topic match a seed": the topic's retrieval shares a unit with the
/// seed's material.
struct TopicHits<'a> {
    agent: &'a Agent,
}

impl seed::TopicMatch for TopicHits<'_> {
    fn matches(&self, seed: &seed::Candidate, group: &channel::Channel) -> bool {
        let Some(topic) = group.topic.as_deref().filter(|t| !t.trim().is_empty()) else {
            return false;
        };
        if seed.material.is_empty() {
            return false;
        }
        let Ok(resp) = self.agent.ix().search(&index::SearchRequest::new(topic)) else {
            return false;
        };
        resp.hits
            .iter()
            .any(|h| seed.material.iter().any(|m| m == h.item.id()))
    }
}

pub(crate) fn original_user(m: &message::Message) -> bool {
    let meta = projection::meta::MessageMeta::of(m.attachment.as_ref());
    m.author == Actor::User && !meta.service && meta.forwarded_from.is_none()
}
