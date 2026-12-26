//! Log segments and the call loop.
//!
//! A new user name, a change to plugin tools, too much material or a nearly
//! full context window rolls a segment over. Switching models keeps the log.
//! The model service adapts the stored history for each call.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use api::events::{
    ActivityFailure, ActivityState, MessageAdded, MessageDelta, QuotaChanged, ToolCalled,
    TurnActivity,
};
use api::views::ToolAction;
use futures::StreamExt;
use model::{Event as LlmEvent, Message, Part, Response, ToolChoice};
use projection::meta::MessageMeta;
use world::log::{self, Role};
use world::quota;
use world::wrapup::Summary;
use world::{
    Actor, ChannelId, ChannelKind, FactKind, MessageId, Outcome, SegmentId, Shape, bond, channel,
    message,
};

use crate::agent::{Agent, Event};
use crate::assemble::{self, Ctx, Member};
use crate::diag;
use crate::endpoint::ChatRole;
use crate::error::{Error, Result};
use crate::meter;
use crate::plugins::TurnTag;
use crate::request::{self, Call, Image};
use crate::text::Names;
use prompt::guard::{self, Guard, Verdict};

/// Most citations a reply keeps, as the model is told.
const CITES_MAX: usize = 3;

/// Whose session a channel's log is: which prefix and which tool list it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogKind {
    Person,
    Host,
}

/// A cancelled future can drop its turn without reaching finish_message.
/// Normal completion and regeneration rollback disarm this guard under
/// the existing connection lock.
struct OpenDraft {
    row: message::Draft,
    owner: Option<Arc<Mutex<world::World>>>,
}

impl Drop for OpenDraft {
    fn drop(&mut self) {
        if let Some(owner) = &self.owner {
            let conn = owner.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self.row.discard(&conn);
        }
    }
}

/// One flow's model-facing state on one channel.
pub(crate) struct Turn {
    pub tag: TurnTag,
    pub channel: ChannelId,
    pub speaker: Actor,
    pub shape: Shape,
    /// Host only: the user wrote this turn, so the actions that need the user's say-so
    /// may run.
    pub authorized: bool,
    /// Only an original message to the host can supply a world-visible note.
    pub note_source: Option<String>,
    /// The harness's wrap-up turn: the only place `wrapup` may be called.
    pub wrapup: bool,
    draft: Option<OpenDraft>,
    /// Only a committed reply may be attached to a seed.
    pub message: Option<MessageId>,
    pub text: String,
    pub actions: Vec<ToolAction>,
    pub level: Option<index::Level>,
    /// Ids shown to the model during this turn, what a reply may cite.
    pub shown: Vec<String>,
    /// A colleague pulled in, who answers after this turn.
    pub joined: Option<world::session::Joined>,
    /// The turn is over: the wrap-up was written.
    pub closed: bool,
    /// Parsed `wrapup` arguments, in a wrap-up turn.
    pub wrapped: Option<world::wrapup::Args>,
    /// The last activity announced for this turn, so only changes are sent.
    pub activity: Option<ActivityState>,
    /// Names the reply's closing hand-off line listed (group replies only).
    pub hand_off: Vec<String>,
    /// The retrieved passages the turn's entry carries, so a second try can leave them out.
    pub material: String,
    /// The request projection dropped material that remains in the log.
    pub(crate) compacted: bool,
    /// A line this turn's person is to post in a group, once the turn is over: the group
    /// and the words.
    pub say: Option<(ChannelId, String)>,
    /// `profile/model` of the last call, for the diagnostics log.
    pub model: String,
    /// A person's opening for a promise that fell due: the person may act on it within
    /// their means, a line in a group they are in included.
    pub promise: bool,
    /// A reminder of the host's own started this turn: it may post in a group, as the user
    /// asked for when setting it.
    pub reminder: bool,
    /// Only the host sees these directions and its intermediate tool exchanges.
    pub private_instructions: Option<String>,
    private_items: Vec<Message>,
    /// A visiting colleague receives only their persona and this question.
    pub guest_context: Option<(String, String)>,
    /// Temporary instruction for a response that needs only this conversation.
    pub guidance: Option<String>,
}

impl Turn {
    pub(crate) fn discard_draft(
        &mut self,
        conn: &world::Connection,
    ) -> world::Result<Option<MessageId>> {
        let Some(draft) = &mut self.draft else {
            return Ok(None);
        };
        let deleted = draft.row.discard(conn)?;
        draft.owner = None;
        let id = draft.row.id();
        self.draft = None;
        Ok(deleted.then_some(id))
    }

    pub fn new(channel: ChannelId, speaker: Actor, shape: Shape) -> Self {
        Self {
            tag: TurnTag::new(),
            channel,
            speaker,
            shape,
            authorized: false,
            note_source: None,
            wrapup: false,
            draft: None,
            message: None,
            text: String::new(),
            actions: Vec::new(),
            level: None,
            shown: Vec::new(),
            joined: None,
            closed: false,
            wrapped: None,
            activity: None,
            hand_off: Vec::new(),
            material: String::new(),
            compacted: false,
            say: None,
            model: String::new(),
            promise: false,
            reminder: false,
            private_instructions: None,
            private_items: Vec::new(),
            guest_context: None,
            guidance: None,
        }
    }

    pub(crate) fn speech_only(&self) -> bool {
        self.guest_context.is_some() || self.guidance.is_some()
    }

    fn private_request(&self) -> bool {
        self.private_instructions.is_some() || self.guest_context.is_some()
    }

    /// Whether the user started this turn: a reply to their own message. Openings,
    /// and interjections are the harness's own initiative.
    pub fn prompted(&self) -> bool {
        matches!(self.shape, Shape::Direct | Shape::Group)
    }

    /// Whether this turn is a reply in a group, where the closing hand-off line applies.
    fn in_group(&self) -> bool {
        matches!(self.shape, Shape::Group | Shape::Interject)
    }
}

/// Ends a turn's activity when the turn's future is dropped before it finished, so a
/// cancelled turn never leaves an indicator behind.
struct ActivityGuard<'a> {
    agent: &'a Agent,
    tag: TurnTag,
    channel: ChannelId,
    speaker: Actor,
    ended: bool,
}

impl Drop for ActivityGuard<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.agent.announce(
                self.tag,
                self.channel,
                &self.speaker,
                ActivityState::Failed {
                    reason: ActivityFailure::Cancelled,
                },
            );
        }
    }
}

fn failure(e: &Error) -> ActivityFailure {
    match e {
        Error::RateLimited { .. } => ActivityFailure::RateLimited,
        Error::QuotaExhausted { .. } => ActivityFailure::QuotaExhausted,
        Error::ImageRejected { .. } => ActivityFailure::ImageUnsupported,
        Error::Refused => ActivityFailure::Refused,
        Error::TimedOut { .. } => ActivityFailure::TimedOut,
        _ => ActivityFailure::Error,
    }
}

fn cache_key(segment: SegmentId) -> String {
    format!("sermo-{segment}")
}

/// Weekday keys of the corpus wording, Monday first.
const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// Most groups a direct chat's opening lists for its person.
const GROUPS_LISTED_MAX: usize = 5;

impl Agent {
    pub(crate) fn log_kind(&self, conn: &world::Connection, ch: ChannelId) -> Result<LogKind> {
        Ok(if channel::get(conn, ch)?.is_host_channel() {
            LogKind::Host
        } else {
            LogKind::Person
        })
    }

    /// Whose model and tools a turn runs on: the host's wherever it speaks (its own
    /// channel, or a group it is in), else those of the channel's log.
    pub(crate) fn turn_kind(&self, turn: &Turn) -> Result<LogKind> {
        if turn.speaker == Actor::Host {
            return Ok(LogKind::Host);
        }
        self.log_kind(&self.db(), turn.channel)
    }

    /// The request shape for a log kind under the role of that kind.
    pub(crate) fn shape_for(
        &self,
        role: &ChatRole,
        kind: LogKind,
        names: &Names,
    ) -> request::Shape {
        let mut tools = match kind {
            LogKind::Person => self.corpus.shared_tools.clone(),
            LogKind::Host => self.corpus.host_tools.clone(),
        };
        // Plugin hook `tool`: enabled plugins' tools follow the built-in ones.
        tools.extend(self.plugin_tools(kind));
        let reasoning = match kind {
            LogKind::Person => role
                .reasoning
                .clone()
                .or_else(|| self.config.agent.reasoning.chat.clone()),
            LogKind::Host => self
                .config
                .agent
                .reasoning
                .host
                .clone()
                .or_else(|| role.reasoning.clone()),
        };
        request::Shape {
            identity: model::Identity::new(&role.profile, &role.model.id),
            reasoning,
            tools,
            user: names.user().to_owned(),
            about: names.about().unwrap_or_default().to_owned(),
        }
    }

    pub(crate) fn ctx<'a>(&'a self, names: &'a Names) -> Ctx<'a> {
        Ctx {
            wording: &self.corpus.wording,
            names,
            scene: (&self.corpus.scene.0, &self.corpus.scene.1),
        }
    }

    /// The prefix blocks of a new segment of `ch`.
    fn prefix(
        &self,
        conn: &world::Connection,
        ch: ChannelId,
        names: &Names,
        summary: Option<&Summary>,
        tail: Option<Tail>,
        carry: usize,
    ) -> Result<([String; 3], Vec<i64>)> {
        let ctx = self.ctx(names);
        let c = channel::get(conn, ch)?;
        let summary = summary.map(|s| crate::budget::clip(&s.text, carry / 2));
        // Before the corpus lock below: `recent` takes it too.
        let (recent, recent_ms): (Vec<(String, String)>, Vec<i64>) = match tail {
            Some(t) => self
                .recent(conn, ch, t.before, carry)?
                .into_iter()
                .map(|(who, text, at)| ((who, text), at))
                .unzip(),
            None => (Vec::new(), Vec::new()),
        };
        if c.is_host_channel() {
            let a = assemble::block_a_host(
                &ctx,
                &self.corpus.host_name,
                self.corpus.personas.layers(),
                self.config.frontend,
            );
            let c_block = assemble::block_c(
                &ctx,
                &assemble::Opening {
                    tones: Vec::new(),
                    topic: None,
                    memories: &[],
                    memory_days: Vec::new(),
                    memory_dues: Vec::new(),
                    memory_owner: None,
                    summary: summary.as_deref(),
                    summary_span: tail
                        .and_then(|t| t.span)
                        .map(|(from, to)| (self.moment(from), self.moment(to))),
                    recent_at: recent_ms.iter().map(|&ms| self.stamp(ms)).collect(),
                    recent: &recent,
                    groups: None,
                    host_here: None,
                    here: Vec::new(),
                },
            );
            return Ok(([a, String::new(), c_block], Vec::new()));
        }
        // The character and its choices survive switching tool transports.
        let a = assemble::block_a(&ctx, c.kind == ChannelKind::Group, false);
        let folio_guard = self.ix();
        let folio = folio_guard.folio();
        // Owner first, then everyone else in id order.
        let mut people = c.persons();
        if let Some(owner) = c.person() {
            people.retain(|p| p != owner);
            people.insert(0, owner.clone());
        }
        people.retain(|p| self.corpus.personas.has_persona(p.as_str()));
        let mut names_of = Vec::new();
        let mut personas = Vec::new();
        for p in &people {
            let display = folio
                .person(p.as_str())?
                .map(|x| x.display)
                .unwrap_or_else(|| p.0.clone());
            let persona = self
                .corpus
                .personas
                .person(folio, p.as_str())?
                .ok_or_else(|| Error::NoPersona(p.clone()))?;
            names_of.push(display);
            personas.push(persona);
        }
        let mut members: Vec<Member<'_>> = names_of
            .iter()
            .zip(&personas)
            .map(|(name, persona)| Member::Person { name, persona })
            .collect();
        if c.has(&Actor::Host) {
            members.push(Member::Host {
                name: &self.corpus.host_name,
                in_world: &self.corpus.personas.layers().in_world,
            });
        }
        let b = assemble::block_b(&ctx, &members);

        // These bytes are fixed for the segment's life: a failed read is an error, not a
        // default tone.
        let mut tones: Vec<(&str, world::trust::Tone)> = Vec::new();
        for (p, name) in people.iter().zip(&names_of) {
            let trust = bond::user_bond(conn, p)?.trust;
            tones.push((
                name.as_str(),
                world::trust::tone(trust, &self.config.world.trust),
            ));
        }
        let reader = people.first();
        let mut memories = match reader {
            Some(p) => log::opening_memories(conn, ch, Some(p))?,
            None => Vec::new(),
        };
        let keep = self.config.agent.opening.memories as usize;
        crate::focus::opening_memories(&mut memories, ch, c.person(), keep);
        let owner = (people.len() == 1).then(|| names_of[0].as_str());
        // A direct chat tells its person which groups he is in, fixed for the segment. A
        // group's log is shared by all its members, so it lists none: its members are the
        // roster above.
        let mut briefs = Vec::new();
        if let (ChannelKind::Direct, Some(me)) = (c.kind, c.person()) {
            for g in channel::groups_of(conn, me)?
                .into_iter()
                .take(GROUPS_LISTED_MAX)
            {
                let mut others = Vec::new();
                for p in g.persons().iter().filter(|p| *p != me) {
                    others.push(
                        folio
                            .person(p.as_str())?
                            .map(|x| x.display)
                            .unwrap_or_else(|| p.0.clone()),
                    );
                }
                briefs.push(assemble::GroupBrief {
                    title: g.name.clone(),
                    others: others.join(self.corpus.wording.get("list.separator")),
                    // A group named after its purpose says it once.
                    purpose: g
                        .topic
                        .clone()
                        .filter(|t| g.name.as_deref().map(str::trim) != Some(t.trim())),
                });
            }
        }
        let groups = match (briefs.is_empty(), names_of.first()) {
            (false, Some(person)) => Some(assemble::Groups {
                person,
                list: &briefs,
            }),
            _ => None,
        };
        let c_block = assemble::block_c(
            &ctx,
            &assemble::Opening {
                tones,
                topic: if c.kind == ChannelKind::Group {
                    c.topic.as_deref()
                } else {
                    None
                },
                memory_days: memories
                    .iter()
                    .map(|f| self.day_label(f.created_at))
                    .collect(),
                memories: &memories,
                memory_dues: memories
                    .iter()
                    .map(|f| f.due.filter(|_| f.kind == FactKind::Plan))
                    .map(|due| due.map(|ms| self.day_label(ms)))
                    .collect(),
                memory_owner: owner,
                summary: summary.as_deref(),
                summary_span: tail
                    .and_then(|t| t.span)
                    .map(|(from, to)| (self.moment(from), self.moment(to))),
                recent_at: recent_ms.iter().map(|&ms| self.stamp(ms)).collect(),
                recent: &recent,
                groups,
                host_here: (c.kind == ChannelKind::Group).then(|| c.has(&Actor::Host)),
                here: if c.kind == ChannelKind::Group {
                    let mut here = names_of.clone();
                    if c.has(&Actor::Host) {
                        here.push(self.corpus.host_name.clone());
                    }
                    here
                } else {
                    Vec::new()
                },
            },
        );
        let pending = memories
            .iter()
            .filter(|f| world::fact::is_open(f))
            .map(|f| f.id.0)
            .collect();
        Ok(([a, b, c_block], pending))
    }

    /// Rehydrate the same attribution as a freshly forwarded message. The stored
    /// sender is the forwarder and the text alone can belong to somebody else.
    pub(crate) fn history_text(&self, names: &Names, m: &message::Message) -> Result<String> {
        let meta = MessageMeta::of(m.attachment.as_ref());
        let Some(origin) = meta.forwarded_from.as_deref() else {
            return Ok(m.text.clone());
        };
        let author = match Actor::parse(origin) {
            Actor::User => names.user().to_owned(),
            Actor::Host => self.corpus.host_name.clone(),
            Actor::Person(p) => self.display(p.as_str())?,
        };
        Ok(self.corpus.wording.fill(
            "harness.forwarded",
            names,
            &[("author", &author), ("text", &m.text)],
        ))
    }

    /// The last `roll.tail` messages with text before `before`, as `(author, text, instant)`.
    fn recent(
        &self,
        conn: &world::Connection,
        ch: ChannelId,
        before: Option<MessageId>,
        carry: usize,
    ) -> Result<Vec<(String, String, i64)>> {
        let n = self.config.agent.roll.tail;
        let names = self.names_now(conn)?;
        let mut out = Vec::new();
        let msgs = message::context_history(conn, ch, before, n.saturating_mul(4).max(n))?;
        for m in msgs.into_iter().rev().filter(|m| !m.text.trim().is_empty()) {
            if out.len() as u32 >= n {
                break;
            }
            let who = match &m.author {
                Actor::User => names.user().to_owned(),
                Actor::Host => self.corpus.host_name.clone(),
                Actor::Person(p) => self
                    .ix()
                    .folio()
                    .person(p.as_str())?
                    .map(|x| x.display)
                    .unwrap_or_else(|| p.0.clone()),
            };
            out.push((who, self.history_text(&names, &m)?, m.at));
        }
        let share = carry / out.len().max(1);
        for (_, text, _) in &mut out {
            if text.len() > share {
                *text = crate::budget::clip(text, share);
            }
        }
        out.reverse();
        Ok(out)
    }

    pub(crate) fn names_now(&self, conn: &world::Connection) -> Result<Names> {
        let name = world::settings::user_name(conn)?;
        let bio = world::settings::user_bio(conn)?;
        Ok(Names::new(
            &self.corpus.placeholder,
            name.as_deref(),
            &self.corpus.wording,
        )
        .with_about(bio.as_deref()))
    }

    /// Open the next segment of a channel. A rollover passes the old segment's summary
    /// and a [`Tail`]: the last messages go into the opening block.
    pub(crate) fn open_segment(
        &self,
        ch: ChannelId,
        summary: Option<&Summary>,
        tail: Option<Tail>,
    ) -> Result<SegmentId> {
        self.build_segment(ch, summary, tail, false)
    }

    /// Read history, permissions and any carried summary from the same
    /// snapshot as the revision attached to the new segment. A conflicting
    /// write fails this transaction instead of blessing a stale prefix.
    fn build_segment(
        &self,
        ch: ChannelId,
        summary: Option<&Summary>,
        tail: Option<Tail>,
        recover: bool,
    ) -> Result<SegmentId> {
        let db = self.db();
        let conn = db.unchecked_transaction().map_err(world::Error::from)?;
        // Another client may have changed the transcript or withdrawn a
        // memory while the old segment was being summarized.
        let summary = if summary.is_some() && log::current_id(&conn, ch)?.is_none() {
            None
        } else {
            summary
        };
        let saved = if recover {
            log::last_summary(&conn, ch)?
        } else {
            None
        };
        let opening = saved.as_ref().or(summary);
        let kind = self.log_kind(&conn, ch)?;
        let (role, _) = self.role_for(kind)?;
        let names = self.names_now(&conn)?;
        let shape = self.shape_for(&role, kind, &names);
        let roll = &self.config.agent.roll;
        let carry = roll.eighth_bytes(roll.window(role.model.context_window));
        let ([a, b, c], pending) = self.prefix(&conn, ch, &names, opening, tail, carry)?;
        let id = log::open_segment(
            &conn,
            ch,
            [a.as_bytes(), b.as_bytes(), c.as_bytes()],
            &shape.to_json_with_pending(pending),
            summary,
            self.now().ms,
        )?;
        conn.commit().map_err(world::Error::from)?;
        Ok(id)
    }

    /// Open a segment with no log behind it to wrap up: the channel's newest stored
    /// summary and its last messages stand in for what the log held.
    pub(crate) fn open_without_log(
        &self,
        ch: ChannelId,
        before: Option<MessageId>,
    ) -> Result<SegmentId> {
        self.build_segment(ch, None, Some(Tail { before, span: None }), true)
    }

    /// The instants the channel's current segment began and last took an entry, if it has
    /// one with entries.
    fn log_span(&self, ch: ChannelId) -> Result<Option<(i64, i64)>> {
        let conn = self.db();
        let Some(seg) = log::current_id(&conn, ch)? else {
            return Ok(None);
        };
        Ok(log::span(&conn, seg)?)
    }

    /// Never send a stale memory back to a model, including for idle wrap-up.
    pub(crate) fn revoked_context(&self, seg: SegmentId) -> Result<bool> {
        let conn = self.db();
        let stored = log::get(&conn, seg)?;
        let Some(shape) = request::Shape::parse(&stored.shape) else {
            return Ok(true);
        };
        if !shape.projected && channel::get(&conn, stored.channel)?.kind == ChannelKind::Group {
            return Ok(true);
        }
        let entries = log::entries(&conn, seg)?;
        drop(conn);
        let mut ids = HashSet::new();
        collect_memory_ids(&mut ids, &String::from_utf8_lossy(&stored.prefix_c));
        for entry in entries {
            if let Some(item) = request::parse(&entry.bytes) {
                for text in request::harness_texts(&item) {
                    collect_memory_ids(&mut ids, text);
                }
            }
        }
        self.memories_revoked(ids)
    }

    fn memories_revoked(&self, ids: HashSet<world::FactId>) -> Result<bool> {
        let conn = self.db();
        for id in ids {
            match world::fact::get(&conn, id) {
                Ok(f)
                    if f.retracted
                        || matches!(f.outcome, Some(Outcome::Dropped | Outcome::Lapsed)) =>
                {
                    return Ok(true);
                }
                Ok(_) | Err(world::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(false)
    }

    /// Why the current segment must roll over, if it must.
    fn must_roll(&self, ch: ChannelId, before: Option<MessageId>) -> Result<Option<Roll>> {
        let conn = self.db();
        let kind = self.log_kind(&conn, ch)?;
        let (role, _) = self.role_for(kind)?;
        let Some(seg) = log::current(&conn, ch)? else {
            return Ok(Some(Roll::Fresh));
        };
        let names = self.names_now(&conn)?;
        let Some(stored) = request::Shape::parse(&seg.shape) else {
            return Ok(Some(Roll::Unreadable));
        };
        if !stored.projected && channel::get(&conn, ch)?.kind == ChannelKind::Group {
            return Ok(Some(Roll::Revoked));
        }
        let rename = !stored.knows(&names)
            || (self.plugins.is_some()
                && stored.tools != self.shape_for(&role, kind, &names).stored().tools);
        let mut ids = HashSet::new();
        collect_memory_ids(&mut ids, &String::from_utf8_lossy(&seg.prefix_c));
        let incoming = before
            .map(|id| message::get(&conn, id))
            .transpose()?
            .map_or(0, |m| m.text.len());
        let entries = log::entries(&conn, seg.id)?;
        drop(conn);
        // Parse one entry at a time. Retaining every decoded image alongside
        // the stored bytes can double a large segment's peak memory.
        let mut material = 0usize;
        let mut entry_bytes = 0usize;
        for entry in entries {
            let Some(item) = request::parse(&entry.bytes) else {
                return Ok(Some(Roll::Unreadable));
            };
            for text in request::harness_texts(&item) {
                collect_memory_ids(&mut ids, text);
                material += text.len();
            }
            entry_bytes += entry.bytes.len();
        }
        if self.memories_revoked(ids)? {
            return Ok(Some(Roll::Revoked));
        }
        if !stored.pending.is_empty() {
            let conn = self.db();
            for id in stored.pending {
                if world::fact::get(&conn, world::FactId(id))?.outcome == Some(Outcome::Done) {
                    return Ok(Some(Roll::Settled));
                }
            }
        }
        if rename {
            return Ok(Some(Roll::Rename));
        }
        let (c, _) = quota::ratios(role.prices(), &self.config.world.cost);
        let roll = &self.config.agent.roll;
        // A per-call fee makes a long segment free to keep: only the window limits it.
        if !role.per_request() && roll.tokens(material) as f64 > roll.threshold(c) {
            return Ok(Some(Roll::Material));
        }
        let window = roll.window(role.model.context_window);
        let known = self
            .filled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&ch)
            .and_then(|&(id, count)| (id == seg.id && count > 0).then_some(count));
        let used = known.unwrap_or_else(|| {
            let bytes = seg.prefix_a.len() + seg.prefix_b.len() + seg.prefix_c.len() + entry_bytes;
            let tools = self.shape_for(&role, kind, &names).tools;
            roll.tokens(bytes + serde_json::to_vec(&tools).map_or(0, |t| t.len()))
        });
        // Reserve the pending user line and one bounded attachment before
        // appending either. The window margin covers output and wrap-up.
        let reserve = incoming.saturating_add(crate::focus::BYTES.min(roll.eighth_bytes(window)));
        if used.saturating_add(roll.tokens(reserve)) as f64
            >= f64::from(window) * roll.window_margin
        {
            return Ok(Some(Roll::Window));
        }
        Ok(None)
    }

    /// Regeneration cannot wrap up the reply it is replacing. Reuse only
    /// a valid live question, otherwise open a new prefix before the exchange.
    pub(crate) fn replay_segment(
        &self,
        ch: ChannelId,
        before: MessageId,
    ) -> Result<(SegmentId, Option<u32>)> {
        let cut = Some(before);
        let seg = match self.must_roll(ch, None)? {
            None => {
                let seg = self.current_segment(ch)?;
                let entries = log::entries(&self.db(), seg)?;
                for entry in entries.iter().rev().filter(|e| e.role == Role::User) {
                    if !self.is_wrapup_request(seg, &entry.bytes)? {
                        return Ok((seg, Some(entry.seq + 1)));
                    }
                }
                self.open_without_log(ch, cut)?
            }
            Some(Roll::Revoked) => self.open_segment(ch, None, None)?,
            Some(Roll::Settled) => self.open_segment(
                ch,
                None,
                Some(Tail {
                    before: cut,
                    span: None,
                }),
            )?,
            Some(_) => self.open_without_log(ch, cut)?,
        };
        Ok((seg, None))
    }

    /// Make sure the channel has a segment that can take the next turn. `before` is a
    /// message about to be appended, which a rollover's tail must not repeat.
    pub(crate) async fn ensure_segment(
        &self,
        ch: ChannelId,
        before: Option<MessageId>,
    ) -> Result<SegmentId> {
        match self.must_roll(ch, before)? {
            None => {}
            Some(Roll::Fresh | Roll::Unreadable) => {
                self.open_without_log(ch, before)?;
            }
            Some(Roll::Settled) => {
                // A manual completion changes the prefix, not what people said.
                // Do not ask the stale segment to judge the same plan again.
                self.open_segment(ch, None, Some(Tail { before, span: None }))?;
            }
            Some(Roll::Revoked) => {
                // A summary or a message tail may repeat the withdrawn information.
                self.open_segment(ch, None, None)?;
            }
            Some(Roll::Rename | Roll::Material | Roll::Window) => {
                self.roll(ch, before).await?;
            }
        }
        self.current_segment(ch)
    }

    /// Roll a channel over: the wrap-up with a summary on the old segment, then a new one.
    pub(crate) async fn roll(&self, ch: ChannelId, before: Option<MessageId>) -> Result<SegmentId> {
        // The span is taken before the wrap-up, which adds its own entries to the old log.
        let span = self.log_span(ch)?;
        let summary = match self.run_wrapup(ch, true).await {
            Ok(summary) => summary,
            Err(Error::Endpoint { detail }) if context_exceeded(&detail) => {
                // A smaller upstream limit can reject even the summary call.
                // Carry the last saved summary and bounded transcript once.
                self.note_wrapup(
                    ch,
                    "wrapup exceeded window",
                    "using the recent conversation",
                );
                return self.open_without_log(ch, before);
            }
            Err(error) => return Err(error),
        };
        self.open_segment(ch, summary.as_ref(), Some(Tail { before, span }))
    }

    /// A segment's prefix blocks and items, in body order.
    pub(crate) fn log(&self, seg: SegmentId) -> Result<Log> {
        let conn = self.db();
        let s = log::get(&conn, seg)?;
        let entries = log::entries(&conn, seg)?;
        drop(conn);
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap_or_default();
        let items = entries
            .into_iter()
            .filter_map(|e| request::parse(&e.bytes))
            .collect();
        Ok(Log {
            system: [text(s.prefix_a), text(s.prefix_b), text(s.prefix_c)],
            items,
        })
    }

    /// Full material a segment has shown, excluding references and short previews.
    pub(crate) fn seen(&self, seg: SegmentId) -> Result<HashSet<String>> {
        self.material_ids(seg, None)
    }

    /// Penalise previously attached excerpts too, but keep the full source
    /// available through get_chunk. The set resets at a segment boundary.
    pub(crate) fn auto_seen(&self, seg: SegmentId, terms: &[String]) -> Result<HashSet<String>> {
        self.material_ids(seg, Some(terms))
    }

    fn material_ids(&self, seg: SegmentId, terms: Option<&[String]>) -> Result<HashSet<String>> {
        let log = self.log(seg)?;
        // Only memory records in the opening are evidence. Copied recent
        // messages and the summary may mention old passage ids.
        let mut out: HashSet<String> = request::full_ids(&log.system[2])
            .filter(|id| {
                id.strip_prefix('m')
                    .is_some_and(|n| n.parse::<i64>().is_ok())
            })
            .map(str::to_owned)
            .collect();
        for item in &log.items {
            for t in request::harness_texts(item) {
                // Ignore ids in user-supplied words before the message tag.
                let attached = t
                    .rsplit_once("\n\n[#msg")
                    .and_then(|(_, tail)| tail.split_once(']'))
                    .filter(|(n, _)| n.parse::<i64>().is_ok())
                    .map_or(t, |(_, body)| body);
                out.extend(request::material_ids(attached, terms).map(str::to_owned));
                if item.role == model::Role::Tool {
                    crate::discovery::collect_opened(t, &mut out);
                }
            }
        }
        Ok(out)
    }

    /// Whether the segment already carries the line that marks passages as possibly
    /// unrelated: said once, it holds for the rest of the log.
    pub(crate) fn low_noted(&self, seg: SegmentId) -> Result<bool> {
        let names = self.segment_names(seg)?;
        let note = assemble::low_note(&self.ctx(&names));
        let log = self.log(seg)?;
        Ok(log
            .items
            .iter()
            .flat_map(request::harness_texts)
            .any(|t| t.contains(&note)))
    }

    pub(crate) fn append(&self, seg: SegmentId, item: &Message) -> Result<()> {
        let bytes = request::to_bytes(item);
        let now = self.now().ms;
        log::append(&self.db(), seg, log_role(item.role), &bytes, now)?;
        Ok(())
    }

    /// Append a harness or user entry.
    pub(crate) fn append_user(
        &self,
        seg: SegmentId,
        text: &str,
        image: Option<&Image>,
    ) -> Result<()> {
        self.append(seg, &request::user(text, image))
    }

    /// The segment's names: what its bytes call the user.
    pub(crate) fn segment_names(&self, seg: SegmentId) -> Result<Names> {
        let shape = log::shape(&self.db(), seg)?;
        Ok(match request::Shape::parse(&shape) {
            Some(shape) => Names::fixed(&self.corpus.placeholder, &shape.user),
            None => self.names_now(&self.db())?,
        })
    }

    /// The weekday word of the local day an instant falls in.
    fn weekday_word(&self, ms: i64) -> String {
        let at = self.now().at(ms);
        let local_minutes = at.ms.div_euclid(world::clock::MINUTE_MS) + i64::from(at.offset_min);
        // 1970-01-01 was a Thursday.
        let weekday = WEEKDAYS[(local_minutes.div_euclid(24 * 60) + 3).rem_euclid(7) as usize];
        self.corpus
            .wording
            .get(&format!("weekday.{weekday}"))
            .to_owned()
    }

    /// An instant as the in-world `(date, weekday, time)`, the way the context line gives
    /// the present.
    pub(crate) fn stamp(&self, ms: i64) -> (String, String, String) {
        let d = world::clock::in_world_date(self.now().at(ms), self.corpus.year_offset);
        (
            format!("{:04}-{:02}-{:02}", d.year, d.month, d.day),
            self.weekday_word(ms),
            world::clock::local_time(self.now().at(ms)),
        )
    }

    /// An instant on one line: date, weekday and time.
    fn moment(&self, ms: i64) -> String {
        let (date, weekday, time) = self.stamp(ms);
        format!("{date} {weekday} {time}")
    }

    /// The in-world date and weekday of the day an instant falls in.
    pub(crate) fn day_label(&self, ms: i64) -> String {
        let d = world::clock::in_world_date(self.now().at(ms), self.corpus.year_offset);
        format!(
            "{:04}-{:02}-{:02} {}",
            d.year,
            d.month,
            d.day,
            self.weekday_word(ms)
        )
    }

    /// The harness context line of one turn: the in-world date, the weekday and time of
    /// day where the user is, and, when it is long, how long ago the user last wrote
    /// (`since`, the instant of that message). It goes in the user's entry, never in the
    /// cached prefix, and is written every turn: a clock quoted once would sit far back in
    /// the log by the time someone asks the time.
    pub(crate) fn context_line(&self, seg: SegmentId, since: Option<i64>) -> Result<String> {
        self.dated_context(seg, since, false)
    }

    pub(crate) fn dated_context(
        &self,
        seg: SegmentId,
        since: Option<i64>,
        future: bool,
    ) -> Result<String> {
        let now = self.now();
        let d = world::clock::in_world_date(now, self.corpus.year_offset);
        let date = format!("{:04}-{:02}-{:02}", d.year, d.month, d.day);
        let names = self.segment_names(seg)?;
        let w = &self.corpus.wording;
        let part = match now.local_minute() / 60 {
            22..=23 | 0..=4 => "night",
            5..=10 => "morning",
            11..=13 => "noon",
            14..=17 => "afternoon",
            _ => "evening",
        };
        let part = format!("daypart.{part}");
        let weekday = self.weekday_word(now.ms);
        let time = world::clock::local_time(now);
        let fields = [
            ("date", date.as_str()),
            ("weekday", weekday.as_str()),
            ("time", time.as_str()),
            ("part", w.get(&part)),
        ];
        let mut line = w.fill("harness.context", &names, &fields);
        // Keep the date anchors beside the original message so wrap-up
        // and later turns can resolve relative dates after midnight.
        let day =
            |offset: i64| self.day_label(now.ms.saturating_add(offset * world::clock::DAY_MS));
        line.push(' ');
        if future {
            line.push_str(&w.fill(
                "harness.context.future",
                &names,
                &[("tomorrow", &day(1)), ("after", &day(2))],
            ));
        } else {
            line.push_str(&w.fill(
                "harness.context.days",
                &names,
                &[("yesterday", &day(-1)), ("before", &day(-2))],
            ));
        }
        for clause in self.holiday_clauses(now, &names) {
            line.push(' ');
            line.push_str(&clause);
        }
        let hours = since.map_or(0, |at| (now.ms - at).max(0) / world::clock::HOUR_MS);
        if hours >= i64::from(self.config.agent.context.gap_hours) {
            let span = if hours >= 48 {
                w.fill("span.days", &names, &[("n", &(hours / 24).to_string())])
            } else {
                w.fill("span.hours", &names, &[("n", &hours.to_string())])
            };
            line.push(' ');
            line.push_str(&w.fill("harness.context.gap", &names, &[("span", &span)]));
        }
        Ok(line)
    }

    /// What the pack's holiday table says about the local day: each holiday of today, and
    /// when today has none, each major one of tomorrow. Plain facts for the context line;
    /// nothing is asked of the reader, and a corpus without the table says nothing.
    fn holiday_clauses(&self, now: world::clock::Now, names: &Names) -> Vec<String> {
        let table = &self.corpus.holidays;
        if table.is_empty() {
            return Vec::new();
        }
        let key = |ms: i64| {
            let d = now.at(ms).local_date();
            format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
        };
        let w = &self.corpus.wording;
        let today = table.get(&key(now.ms)).map_or(&[][..], Vec::as_slice);
        if !today.is_empty() {
            return today
                .iter()
                .map(|h| {
                    let (k, fields) = if h.note.is_empty() {
                        ("harness.context.holiday", vec![("name", h.name.as_str())])
                    } else {
                        (
                            "harness.context.holiday.note",
                            vec![("name", h.name.as_str()), ("note", h.note.as_str())],
                        )
                    };
                    w.fill(k, names, &fields)
                })
                .collect();
        }
        table
            .get(&key(now.ms + world::clock::DAY_MS))
            .into_iter()
            .flatten()
            .filter(|h| h.major)
            .map(|h| w.fill("harness.context.holiday.eve", names, &[("name", &h.name)]))
            .collect()
    }

    /// One model call on the channel's current segment, streamed. The reply is appended
    /// verbatim and its usage metered before anything else happens.
    pub(crate) async fn call(&self, turn: &mut Turn, choice: ToolChoice) -> Result<Response> {
        let kind = self.turn_kind(turn)?;
        let (role, ep) = self.role_for(kind)?;
        let seg = self.current_segment(turn.channel)?;
        let names = self.segment_names(seg)?;
        let mut shape = self.shape_for(&role, kind, &names);
        // Emulated tools do not answer a wrap-up reliably, but structured output does: the
        // call carries no tools and asks for the `wrapup` arguments as one JSON document.
        let policy = ep.requested_tool("wrapup");
        let needs_json = role.model.emulated_tools() || policy.is_none();
        let structured = turn.wrapup && needs_json;
        let schema = structured
            .then(|| shape.tools.iter().find(|t| t.name == "wrapup"))
            .flatten()
            .map(|t| t.parameters.clone());
        let choice = if structured { ToolChoice::Auto } else { choice };
        if structured {
            shape.tools.clear();
        } else if !turn.wrapup && needs_json {
            // This endpoint never needs a wrap-up tool in its cached menu.
            shape.tools.retain(|tool| tool.name != "wrapup");
        }
        let mode = crate::tool_mode::Mode::for_model(&role.model);
        let text_mode = mode == crate::tool_mode::Mode::Text;
        // Some native endpoints keep selection on Auto for the whole log.
        // PreferNone does not suppress a final call on those endpoints.
        let last = choice == ToolChoice::None
            || turn.speech_only()
            || (choice == ToolChoice::PreferNone
                && (text_mode || policy != Some(ToolChoice::Auto)));
        let mut log = self.log(seg)?;
        if let Some((persona, question)) = &turn.guest_context {
            shape.tools.clear();
            log.system[1] = persona.clone();
            log.system[2].clear();
            log.items = vec![request::user(question, None)];
        } else if let Some(guide) = &turn.guidance {
            shape.tools.clear();
            // The speech-only constraint applies to this reply, not to
            // the stable instructions at the head of the conversation.
            // Attach only to this request's copy of the final harness entry.
            // The next speaker sees the actual conversation, never this cue.
            if let Some(Part::Text(text)) = log.items.last_mut().and_then(|m| m.parts.first_mut()) {
                text.push_str("\n\n");
                text.push_str(guide);
            }
        } else if let Some(instructions) = &turn.private_instructions {
            shape.tools.retain(|t| !request::private_host_tool(&t.name));
            log.system[2].push_str("\n\n");
            log.system[2].push_str(instructions);
            log.items.extend_from_slice(&turn.private_items);
        }
        // A visibility-filtered copy for this participant only. Keep the
        // shared transcript, private host calls and cached prefix unchanged.
        if !turn.wrapup
            && !turn.private_request()
            && let Actor::Person(person) = &turn.speaker
            && let Some(Part::Text(text)) = log.items.last_mut().and_then(|m| m.parts.first_mut())
        {
            let scenes = world::scene::recent(&self.db(), turn.channel, 12).unwrap_or_default();
            for s in scenes
                .iter()
                .filter(|s| s.visible_to(person.as_str()))
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                text.push_str(&format!(
                    "\n[{} / {}] {}",
                    s.plugin,
                    s.name,
                    plugin_api::clip(&s.text, 512)
                ));
            }
        }
        // A model that cannot see gets the pictures in words. One that refused a picture
        // is asked again with the newest one only: its history must not fail every turn.
        let model_key = format!("{}/{}", role.profile.name, role.model.id);
        let learned = self
            .sightless
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&model_key);
        let described;
        let items = if (learned || !role.model.sees()) && request::has_picture(&log.items) {
            let note = self
                .corpus
                .wording
                .fill("harness.picture_unseen", &names, &[]);
            described = request::without_pictures(&log.items, role.model.sees(), &note);
            &described
        } else {
            &log.items
        };
        let sent_picture = request::has_picture(items);
        turn.model = model_key.clone();
        let wrapup = turn.wrapup;
        let roll = &self.config.agent.roll;
        let window = roll.window(role.model.context_window);
        let room =
            (f64::from(window) * roll.window_margin * roll.bytes_per_token.max(0.1)) as usize;
        let build = |messages: &[Message], retry: bool| {
            let mut request = request::build(&Call {
                shape: &shape,
                cache_key: cache_key(seg),
                system: [&log.system[0], &log.system[1], &log.system[2]],
                messages,
                choice: choice.clone(),
            });
            request.output_schema = schema.clone();
            let fitted = crate::budget::fit(&mut request, room, retry, wrapup);
            mode.prepare(&mut request, &self.corpus.wording, wrapup);
            (request, fitted)
        };
        let (mut req, mut compacted) = build(items, false);
        let mut size_retry = false;
        // What counts as no reply: boilerplate, a document or a tool call written as
        // speech, nothing at all. A wrap-up is a document by design.
        let guard = (!turn.wrapup).then(|| {
            let tools = shape.tools.iter().chain(&self.corpus.shared_tools);
            self.corpus.rules.for_tools(tools.map(|t| t.name.as_str()))
        });
        let speaker_names = self.speaker_names(turn);
        let limits = &self.config.agent.timeout;
        let first_wait = Duration::from_secs(limits.first_token_secs.max(1));
        let total_wait = Duration::from_secs(limits.total_secs.max(limits.first_token_secs).max(1));
        let mut retried = false;
        let (reply, refused) = loop {
            let started = tokio::time::Instant::now();
            let first_by = started + first_wait;
            let total_by = started + total_wait;
            // A request sent whole (a structured wrap-up) answers inside `stream`, so only
            // the total allowance fits it.
            let open_by = if !req.streams_deltas() {
                total_by
            } else {
                first_by
            };
            let mut events = match tokio::time::timeout_at(open_by, ep.stream(&req)).await {
                Ok(Ok(events)) => events,
                Ok(Err(e)) => {
                    let error = self.picture_refusal(e, sent_picture, &model_key);
                    // No response or tool side effect has been emitted yet.
                    if !size_retry
                        && !wrapup
                        && !retried
                        && let Error::Endpoint { detail } = &error
                        && context_exceeded(detail)
                        && let (smaller, true) = build(items, true)
                        && smaller.messages != req.messages
                    {
                        size_retry = true;
                        compacted = true;
                        req = smaller;
                        continue;
                    }
                    return Err(error);
                }
                Err(_) => return Err(self.timed_out(turn, open_by - started)),
            };
            let mut began = !req.streams_deltas();
            let mut done = None;
            let mut failure = None;
            // Text that may still turn out to be a canned refusal is held back, so a
            // refusal never reaches the screen.
            let mut held = String::new();
            let mut holding = true;
            // Closing lines, and lines that may be the harness's own text, are held back
            // until it is known they are not.
            let marks = assemble::closing_marks(
                &self.corpus.wording,
                turn.in_group(),
                matches!(turn.speaker, Actor::Person(_)),
            );
            let mark_list = marks.list();
            let mut hold = Holdback::default();
            loop {
                let by = if began { total_by } else { first_by };
                let event = match tokio::time::timeout_at(by, events.next()).await {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(_) => {
                        failure = Some(self.timed_out(turn, by - started));
                        break;
                    }
                };
                began = true;
                match event {
                    Ok(LlmEvent::TextDelta(delta))
                        if !turn.wrapup && !turn.private_request() && !text_mode =>
                    {
                        if holding {
                            held.push_str(&delta);
                            let settled = guard
                                .as_ref()
                                .is_none_or(|g| g.judge(&held, false) == Verdict::Fine);
                            if settled
                                && assemble::refusal(&held, self.corpus.cjk)
                                    == assemble::Refusal::No
                            {
                                holding = false;
                                let all =
                                    guard::strip_names(&std::mem::take(&mut held), &speaker_names);
                                self.stream_text(turn, &mut hold, &mark_list, all)?;
                            }
                        } else {
                            self.stream_text(turn, &mut hold, &mark_list, delta)?;
                        }
                    }
                    Ok(LlmEvent::Done(r)) => done = Some(r),
                    Ok(_) => {}
                    Err(e) => {
                        failure = Some(self.picture_refusal(e, sent_picture, &model_key));
                        break;
                    }
                }
            }
            drop(events);
            let reply = match (failure, done) {
                (None, Some(r)) => r,
                (failure, _) => {
                    // Nothing reached the log; a message row with no text yet goes too.
                    if turn.text.is_empty() {
                        turn.discard_draft(&self.db())?;
                    }
                    return Err(failure.unwrap_or_else(|| Error::Endpoint {
                        detail: "the reply ended before it was complete".into(),
                    }));
                }
            };
            if sent_picture {
                self.sightless
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&model_key);
            }
            // Validate the whole envelope before streaming any of its bytes.
            let mut reply = reply;
            let valid = turn.wrapup || mode.decode(&mut reply, &shape.tools, items.len(), last);
            let reply = if structured {
                adopt_json_call(reply)
            } else if turn.wrapup || !valid {
                reply
            } else {
                self.tidied(turn, self.cut_leak(turn, reply), &speaker_names)
            };
            let why = if valid {
                self.rejection(turn, guard.as_ref(), &reply)
            } else {
                Some("invalid tool envelope")
            };
            if text_mode && valid && !turn.wrapup && !turn.private_request() {
                held = reply.text();
            }
            let refused = why.is_some();
            if !refused && !held.is_empty() {
                let held = guard::strip_names(&held, &speaker_names);
                self.stream_text(turn, &mut hold, &mark_list, held)?;
            }
            // What is still held at the end is the closing line itself, harness text the
            // reply ran on into, or a start of speech that only looked like one.
            if !refused && !hold.tail.is_empty() {
                let after = hold.streamed || !turn.text.is_empty();
                if let Some(at) = self
                    .corpus
                    .leaks
                    .find(&hold.tail, after, hold.mid, &mark_list)
                {
                    hold.tail.truncate(at);
                }
                if !hold.tail.is_empty()
                    && assemble::split_closing(&hold.tail, marks).text == hold.tail
                {
                    let rest = std::mem::take(&mut hold.tail);
                    self.stream_delta(turn, &mut hold.streamed, rest)?;
                }
            }
            if let Some(why) = why {
                self.diagnose_why(turn, "refused", why, &reply.text());
            }
            if refused && !retried {
                // A fresh request, paid like any other; the refusal is not kept. A long
                // passage unrelated to the talk is a likely trigger, so this one goes
                // without the turn's passages (the log keeps them).
                retried = true;
                self.record_usage(turn, seg, &role.model.id, &role, reply.usage, None)?;
                if !turn.material.is_empty() {
                    req = build(&request::without_text(items, &turn.material), size_retry).0;
                    compacted = true;
                }
                if !valid {
                    req.messages.push(Message::user(
                        self.corpus.wording.get("harness.tools.finish"),
                    ));
                }
                continue;
            }
            break (reply, refused);
        };
        if refused {
            // Twice in a row: the turn fails, and the log keeps no words that are not the
            // person's.
            self.record_usage(turn, seg, &role.model.id, &role, reply.usage, None)?;
            return Err(Error::Refused);
        }
        let item = Message::assistant(reply.parts.clone());
        let entry = if turn.private_request() {
            turn.private_items.push(item);
            None
        } else {
            Some(request::to_bytes(&item))
        };
        self.record_usage(turn, seg, &role.model.id, &role, reply.usage, entry)?;
        turn.compacted |= compacted;
        if turn.compacted && !turn.wrapup && !turn.private_request() {
            // The provider counted a shorter projection. Re-evaluate the
            // intact log before extending this conversation.
            self.filled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&turn.channel);
        }
        Ok(reply)
    }

    /// One line in the diagnostics log: what ended the turn and the first of the endpoint's
    /// words.
    pub(crate) fn diagnose(&self, turn: &Turn, what: &str, text: &str) {
        self.diagnose_why(turn, what, "", text);
    }

    /// [`Agent::diagnose`] with the rule that ended the reply (`why` empty: none).
    pub(crate) fn diagnose_why(&self, turn: &Turn, what: &str, why: &str, text: &str) {
        let channel = turn.channel.to_string();
        let mut fields = vec![
            ("what", what),
            ("channel", channel.as_str()),
            ("speaker", turn.speaker.as_str()),
            ("model", turn.model.as_str()),
        ];
        let why = why.replace(' ', "_");
        if !why.is_empty() {
            fields.push(("reason", why.as_str()));
        }
        diag::record(&self.config.logs, self.now().ms, &fields, text);
    }

    /// The names the speaker's lines must not start with: the interface adds them.
    fn speaker_names(&self, turn: &Turn) -> Vec<String> {
        match &turn.speaker {
            Actor::Person(p) => self.display(p.as_str()).ok().into_iter().collect(),
            Actor::Host => vec![self.corpus.host_name.clone()],
            Actor::User => Vec::new(),
        }
    }

    /// A reply with its text tidied ([`guard::tidy`]): what the log and the message keep.
    fn tidied(&self, turn: &Turn, mut reply: Response, names: &[String]) -> Response {
        let marks = assemble::closing_marks(
            &self.corpus.wording,
            turn.in_group(),
            matches!(turn.speaker, Actor::Person(_)),
        );
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for part in &mut reply.parts {
            if let Part::Text(t) = part {
                *t = guard::tidy(t, &names, &marks.list());
            }
        }
        reply
    }

    /// Why a finished reply is no reply, if it is not: a canned error, boilerplate, a
    /// document or a call written as speech, nothing. A call made is a reply of its own.
    fn rejection(
        &self,
        turn: &Turn,
        guard: Option<&Guard<'_>>,
        reply: &Response,
    ) -> Option<&'static str> {
        if reply.tool_calls().next().is_some() {
            return None;
        }
        let text = reply.text();
        if assemble::refusal(&text, self.corpus.cjk) == assemble::Refusal::Is {
            return Some("canned");
        }
        let visible = assemble::visible_text(&text, (&self.corpus.scene.0, &self.corpus.scene.1));
        match guard?.judge(&visible, true) {
            Verdict::Bad("empty") if !turn.text.is_empty() => None,
            Verdict::Bad(why) => Some(why),
            _ => None,
        }
    }

    /// A call that outlasted its allowance: the turn fails with a line in the log.
    fn timed_out(&self, turn: &Turn, after: Duration) -> Error {
        let e = Error::TimedOut {
            after_secs: after.as_secs(),
        };
        if !turn.wrapup {
            self.diagnose_why(turn, "timed out", "", &e.to_string());
        }
        e
    }

    /// The error of a failed call. A client error on a request that carried a picture is
    /// taken as the endpoint refusing the picture (the answer rarely says so in a way that
    /// can be matched), and the model is remembered as not seeing.
    fn picture_refusal(&self, e: model::Error, sent_picture: bool, model_key: &str) -> Error {
        if sent_picture && e.rejects_image() {
            self.sightless
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(model_key.to_owned());
            Error::ImageRejected {
                detail: e.to_string(),
            }
        } else {
            e.into()
        }
    }

    /// Commit a reply's log entry and meter row together. Refused attempts are
    /// charged too, but their text never enters the conversation.
    fn record_usage(
        &self,
        turn: &Turn,
        seg: SegmentId,
        model: &str,
        role: &ChatRole,
        u: model::Usage,
        entry: Option<Vec<u8>>,
    ) -> Result<()> {
        let now = self.now().ms;
        world::atomic(&self.db(), |conn| {
            if let Some(bytes) = entry {
                log::append(conn, seg, Role::Assistant, &bytes, now)?;
            }
            meter::record(
                conn,
                now,
                turn.shape,
                Some(turn.channel),
                model,
                u,
                role.prices(),
                role.cache_write_ratio(),
                role.per_request(),
                &self.config.world.cost,
                &self.config.agent.cost,
            )?;
            Ok(())
        })?;
        let total = u
            .uncached_in
            .saturating_add(u.cached_in)
            .saturating_add(u.cache_write_in)
            .saturating_add(u.output);
        // Private projections have different tool lists and context lengths.
        if !turn.private_request() && !turn.wrapup {
            let mut filled = self.filled.lock().unwrap_or_else(|e| e.into_inner());
            if total > u.output {
                filled.insert(turn.channel, (seg, total));
            } else {
                // Some proxies omit input usage even when they report output.
                filled.remove(&turn.channel);
            }
        }
        self.emit_quota()
    }

    /// Cut a reply where it starts reproducing harness text, so neither the log nor the
    /// message keeps it. What went is written to the diagnostics log.
    fn cut_leak(&self, turn: &Turn, mut reply: Response) -> Response {
        let full = reply.text();
        let marks = assemble::closing_marks(
            &self.corpus.wording,
            turn.in_group(),
            matches!(turn.speaker, Actor::Person(_)),
        );
        let Some(at) = self.corpus.leaks.find(&full, false, false, &marks.list()) else {
            return reply;
        };
        self.diagnose(turn, "leak cut", &full[at..]);
        let mut seen = 0;
        reply.parts.retain_mut(|part| {
            let Part::Text(t) = part else { return true };
            let keep = at.saturating_sub(seen).min(t.len());
            seen += t.len();
            t.truncate(keep);
            !t.is_empty()
        });
        reply
    }

    /// Show a piece of a reply as it arrives, keeping back trailing lines that are or may
    /// become closing lines, and any that is or may become the harness's own text (what
    /// follows that is never shown).
    fn stream_text(
        &self,
        turn: &mut Turn,
        hold: &mut Holdback,
        marks: &[&str],
        delta: String,
    ) -> Result<()> {
        hold.tail.push_str(&delta);
        let after = hold.streamed || !turn.text.is_empty();
        let upto = self
            .corpus
            .leaks
            .hold_from(&hold.tail, after, hold.mid, marks)
            .unwrap_or(hold.tail.len());
        let n = assemble::shown_len(&hold.tail[..upto], marks);
        if n > 0 {
            let rest = hold.tail.split_off(n);
            let shown = std::mem::replace(&mut hold.tail, rest);
            hold.mid = !shown.ends_with('\n');
            self.stream_delta(turn, &mut hold.streamed, shown)?;
        }
        Ok(())
    }

    /// Show a piece of the reply as it arrives. A later step's text joins the earlier
    /// one on a new line, as stored.
    fn stream_delta(&self, turn: &mut Turn, streamed: &mut bool, mut delta: String) -> Result<()> {
        if !std::mem::replace(streamed, true) && !turn.text.is_empty() {
            delta.insert(0, '\n');
        }
        let id = self.message_for(turn)?;
        self.set_activity(turn, ActivityState::Writing);
        turn.tag.delta += 1;
        self.emit_scoped(
            Event::MessageDelta(MessageDelta {
                channel: crate::view::channel_id(turn.channel),
                message: crate::view::message_id(id),
                author: crate::view::author(&turn.speaker),
                delta,
            }),
            Some(turn.tag),
        );
        Ok(())
    }

    pub(crate) fn emit_quota(&self) -> Result<()> {
        let _order = self.quota_events.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.now();
        let conn = self.db();
        let tier = world::settings::intensity(&conn)?;
        let status = quota::status(&conn, tier, now.ms, &self.config.world.quota)?;
        let view = crate::view::quota_status(&conn, &status, now, &self.config.world)?;
        drop(conn);
        self.emit(Event::QuotaChanged(QuotaChanged { status: view }));
        Ok(())
    }

    /// The turn's message, created (empty) the first time something is shown under it.
    fn message_for(&self, turn: &mut Turn) -> Result<MessageId> {
        if let Some(draft) = &turn.draft {
            return Ok(draft.row.id());
        }
        let row = message::Draft::start(&self.db(), turn.channel, &turn.speaker, self.now().ms)?;
        let id = row.id();
        turn.draft = Some(OpenDraft {
            row,
            owner: Some(self.world.clone()),
        });
        Ok(id)
    }

    pub(crate) fn show_action(&self, turn: &mut Turn, action: ToolAction) -> Result<()> {
        let id = self.message_for(turn)?;
        self.emit(Event::ToolCalled(ToolCalled {
            channel: crate::view::channel_id(turn.channel),
            message: crate::view::message_id(id),
            author: crate::view::author(&turn.speaker),
            action: action.clone(),
        }));
        turn.actions.push(action);
        Ok(())
    }

    fn announce(&self, tag: TurnTag, channel: ChannelId, speaker: &Actor, state: ActivityState) {
        self.emit_scoped(
            Event::TurnActivity(TurnActivity {
                channel: crate::view::channel_id(channel),
                author: crate::view::author(speaker),
                state,
            }),
            Some(tag),
        );
    }

    /// Announce the turn's activity if it changed. The wrap-up is invisible.
    pub(crate) fn set_activity(&self, turn: &mut Turn, state: ActivityState) {
        if turn.wrapup || turn.activity.as_ref() == Some(&state) {
            return;
        }
        self.announce(turn.tag, turn.channel, &turn.speaker, state.clone());
        turn.activity = Some(state);
    }

    /// Run the model on a turn until it answers in text, or the step budget is spent. The last step prefers a text reply.
    /// The turn's activity runs from here to the end, on every path out.
    pub(crate) async fn run(&self, turn: &mut Turn, max_steps: u32) -> Result<()> {
        let mut guard = ActivityGuard {
            agent: self,
            tag: turn.tag,
            channel: turn.channel,
            speaker: turn.speaker.clone(),
            ended: turn.wrapup,
        };
        let out = self.run_steps(turn, max_steps).await;
        if out.is_err() {
            // What the screen showed before the failure is the message, not an empty row.
            let _ = self.finish_message(turn);
        }
        guard.ended = true;
        let end = match &out {
            Ok(()) => ActivityState::Done,
            Err(e) => {
                // A refusal already left its own line, with the words.
                if !matches!(e, Error::Refused) && !turn.wrapup {
                    self.diagnose(turn, "failed", &e.to_string());
                }
                ActivityState::Failed { reason: failure(e) }
            }
        };
        self.set_activity(turn, end);
        out
    }

    async fn run_steps(&self, turn: &mut Turn, max_steps: u32) -> Result<()> {
        let max_steps = if turn.speech_only() {
            1
        } else {
            max_steps.max(1)
        };
        for step in 0..max_steps {
            let last = step + 1 == max_steps;
            let choice = if last {
                ToolChoice::PreferNone
            } else {
                ToolChoice::Auto
            };
            self.set_activity(turn, ActivityState::Thinking);
            let reply = self.call(turn, choice).await?;
            let text =
                assemble::visible_text(&reply.text(), (&self.corpus.scene.0, &self.corpus.scene.1));
            let calls: Vec<_> = reply.tool_calls().collect();
            if !text.is_empty() && (calls.is_empty() || !turn.private_request()) {
                if !turn.text.is_empty() {
                    turn.text.push('\n');
                }
                turn.text.push_str(&text);
            }
            if calls.is_empty() || turn.speech_only() {
                break;
            }
            let seg = self.current_segment(turn.channel)?;
            let mut results = Vec::with_capacity(calls.len());
            let (role, _) = self.role_for(self.turn_kind(turn)?)?;
            let roll = &self.config.agent.roll;
            let quarter = roll
                .eighth_bytes(roll.window(role.model.context_window))
                .saturating_mul(2);
            let share = (quarter / calls.len()).max(256);
            for (id, name, args) in &calls {
                self.set_activity(
                    turn,
                    ActivityState::Tool {
                        name: (*name).into(),
                    },
                );
                match self.dispatch(turn, name, args).await {
                    Ok(output) => {
                        // Plugin hook `tool_result`: plugins may reword the result.
                        let output = if turn.wrapup {
                            output
                        } else {
                            self.plugin_result(turn, name, args, output).await
                        };
                        let output = if output.len() > share {
                            crate::budget::tool_text(&output, share)
                        } else {
                            output
                        };
                        results.push(request::tool_result_part(id, output));
                    }
                    Err(e) => {
                        // The reply with these calls is already in the log; every call
                        // needs an output or the endpoint refuses the channel from now on.
                        for (id, _, _) in &calls[results.len()..] {
                            results.push(request::failed_tool_result(id));
                        }
                        if !turn.private_request() {
                            let _ = self.append(seg, &request::tool_results(results));
                        }
                        return Err(e);
                    }
                }
            }
            let item = request::tool_results(results);
            if turn.private_request() {
                turn.private_items.push(item);
            } else {
                self.append(seg, &item)?;
            }
            // A colleague pulled in speaks next; the caller resumes after him.
            if turn.closed || turn.joined.is_some() {
                break;
            }
        }
        self.finish_message(turn)?;
        // A visitor or group host contributes only the words actually published.
        if turn.private_request() && !turn.text.trim().is_empty() {
            let item = Message::assistant(vec![Part::Text(turn.text.clone())]);
            self.append(self.current_segment(turn.channel)?, &item)?;
        }
        Ok(())
    }

    pub(crate) fn current_segment(&self, ch: ChannelId) -> Result<SegmentId> {
        log::current_id(&self.db(), ch)?
            .ok_or_else(|| Error::Invalid(format!("channel {ch} has no log")))
    }

    /// Store a turn's message with its text, actions and meta, and announce it.
    fn complete(
        &self,
        turn: &mut Turn,
        reply: Option<MessageId>,
        meta: &MessageMeta,
    ) -> Result<()> {
        let id = self.message_for(turn)?;
        let actions = (!turn.actions.is_empty())
            .then(|| serde_json::to_value(&turn.actions))
            .transpose()?;
        let meta = (!meta.is_empty())
            .then(|| serde_json::to_value(meta))
            .transpose()?;
        let conn = self.db();
        let draft = turn.draft.as_mut().expect("reserved above");
        let stored = world::atomic(&conn, |conn| {
            let target = Self::quote(conn, turn.channel, id, reply)?;
            draft
                .row
                .complete(conn, &turn.text, actions.as_ref(), meta.as_ref(), target)
        })?;
        draft.owner = None;
        turn.draft = None;
        turn.message = Some(id);
        let shown = crate::view::message(&conn, &stored, self.now().offset_min);
        drop(conn);
        turn.actions.clear();
        self.emit_scoped(
            Event::MessageAdded(MessageAdded { message: shown }),
            Some(turn.tag),
        );
        Ok(())
    }

    /// Citations for the `[#id]`s in a reply that were shown in this session: in this
    /// turn (`shown`) or anywhere in the channel's current log.
    pub(crate) fn citations(
        &self,
        ch: ChannelId,
        text: &str,
        shown: &[String],
    ) -> Result<Vec<world::Citation>> {
        // Bound first: a guard in a `match` scrutinee would live through the arms.
        let current = log::current_id(&self.db(), ch)?;
        let seen = match current {
            Some(seg) => self.seen(seg)?,
            None => HashSet::new(),
        };
        let mut out: Vec<world::Citation> = Vec::new();
        let ix = self.ix();
        for id in api::cites::ids(text) {
            // The model is told at most three; the rest are not kept.
            if out.len() >= CITES_MAX {
                break;
            }
            let Some(id) = assemble::resolve_id(&id, shown.iter().chain(seen.iter())) else {
                continue;
            };
            if out.iter().any(|c| c.chunk_id == id) {
                continue;
            }
            if let Some(u) = ix.folio().unit_by_id(&id)? {
                out.push(crate::view::unit_citation(&u));
            }
        }
        Ok(out)
    }

    /// Mark the reply `id` as answering `target`, which a person named on a closing line.
    /// Quoting what is not in this channel, comes later, or is the message right before
    /// this one changes nothing: the line was a slip.
    fn quote(
        conn: &world::Connection,
        ch: ChannelId,
        id: MessageId,
        target: Option<MessageId>,
    ) -> world::Result<Option<MessageId>> {
        let Some(target) = target.filter(|target| *target < id) else {
            return Ok(None);
        };
        let quoted = match message::get(conn, target) {
            Ok(m) => m,
            Err(world::Error::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        if quoted.channel != ch
            || message::history(conn, ch, Some(id), 1)?
                .first()
                .is_some_and(|m| m.id == target)
        {
            return Ok(None);
        }
        Ok(Some(target))
    }

    /// Store the turn's reply text with its actions and citations, and announce it.
    fn finish_message(&self, turn: &mut Turn) -> Result<()> {
        if turn.wrapup || (turn.draft.is_none() && turn.text.is_empty()) {
            return Ok(());
        }
        // A hand-over with nothing said first: the colleague's answer is the reply, so
        // no empty bubble stays behind.
        if turn.joined.is_some() && turn.text.trim().is_empty() {
            turn.discard_draft(&self.db())?;
            turn.text.clear();
            turn.actions.clear();
            return Ok(());
        }
        let marks = assemble::closing_marks(
            &self.corpus.wording,
            turn.in_group(),
            matches!(turn.speaker, Actor::Person(_)),
        );
        let closing = assemble::split_closing(&turn.text, marks);
        turn.text = closing.text.clone();
        let mut reply = None;
        // Guests and guided replies can speak but cannot take actions.
        if !turn.speech_only() {
            turn.hand_off = closing.hand_off.clone();
            reply = closing.reply;
            if let Some((group, words)) = &closing.say {
                self.plan_say(turn, group, words)?;
            }
            if closing.find.is_some() || closing.group.is_some() {
                self.propose(turn, closing)?;
            }
        }
        if turn.in_group() {
            // A model that starts by repeating the message before it word for word: the
            // copy is not this person's line.
            let before = message::history(
                &self.db(),
                turn.channel,
                turn.draft.as_ref().map(|d| d.row.id()),
                1,
            )?;
            if let Some(prev) = before.first().filter(|m| m.author != turn.speaker) {
                let echo = prev.text.trim();
                if echo.chars().count() >= 8
                    && let Some(rest) = turn.text.trim_start().strip_prefix(echo)
                {
                    turn.text = rest.trim_start().to_owned();
                }
            }
        }
        // Marks that name no source (a memory id, a tag, a made-up id) are not speech.
        let cites = if !turn.speech_only() {
            self.citations(turn.channel, &turn.text, &turn.shown)?
        } else {
            Vec::new()
        };
        turn.text = api::cites::drop_unless(&turn.text, |ids| {
            ids.iter().any(|id| {
                cites.iter().any(|c| {
                    c.chunk_id == *id || c.chunk_id.rsplit_once(':').is_some_and(|(_, t)| t == *id)
                })
            })
        });
        // No words are left (a turn that ended on a tool call, or wrote only closing
        // lines): no empty message is stored. What the turn offered is kept under a fixed
        // line; anything else is dropped.
        if turn.text.trim().is_empty() {
            if turn.actions.iter().any(is_offer) {
                let names = self.segment_names(self.current_segment(turn.channel)?)?;
                turn.text = self.corpus.wording.fill("harness.offer_only", &names, &[]);
            } else {
                turn.discard_draft(&self.db())?;
                turn.text.clear();
                turn.actions.clear();
                return Ok(());
            }
        }
        let meta = MessageMeta {
            cites,
            confidence: turn.level,
            ..MessageMeta::default()
        };
        self.complete(turn, reply, &meta)
    }
}

fn context_exceeded(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "context window exceeded",
        "prompt is too long",
        "input token count exceeds",
        "上下文长度超限",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// What a streamed reply still holds back, and where the shown part stands.
#[derive(Default)]
struct Holdback {
    /// Not shown yet.
    tail: String,
    /// Whether anything was shown for this reply.
    streamed: bool,
    /// Whether what was shown ended inside a line.
    mid: bool,
}

/// A segment as a request is built from it.
pub(crate) struct Log {
    pub system: [String; 3],
    pub items: Vec<Message>,
}

impl Log {
    /// Match the original words and their message tag in this segment, never
    /// a similar reply, a tool result or an earlier segment's prefix.
    pub(crate) fn contains_user_message(&self, m: &message::Message) -> bool {
        let line = assemble::entry(&[&m.text, &assemble::message_tag(m.id)]);
        self.items
            .iter()
            .filter(|entry| entry.role == model::Role::User)
            .flat_map(request::harness_texts)
            .any(|text| text.contains(&line))
    }
}

/// Whether an action is a choice the user is shown, which has no meaning without words.
fn is_offer(a: &ToolAction) -> bool {
    match a {
        ToolAction::FindPeople { persons, .. } | ToolAction::InviteToGroup { persons, .. } => {
            !persons.is_empty()
        }
        ToolAction::CreateGroup { members, .. } => !members.is_empty(),
        _ => false,
    }
}

/// Accept only the wrap-up document or a single legacy wrap-up envelope.
fn adopt_json_call(mut reply: Response) -> Response {
    let raw = reply.text();
    let doc = crate::wrapup_json::document(&raw).or_else(|| {
        let (name, args, _) = assemble::text_call(&raw)?;
        (name == "wrapup").then_some(args)
    });
    reply.parts.retain(|p| !matches!(p, Part::ToolCall { .. }));
    if let Some(args_json) = doc {
        reply.parts = vec![Part::ToolCall {
            id: "json_call_0".into(),
            name: "wrapup".into(),
            args_json,
        }];
    }
    reply
}

fn log_role(role: model::Role) -> Role {
    match role {
        model::Role::User => Role::User,
        model::Role::Assistant => Role::Assistant,
        model::Role::Tool => Role::Tool,
    }
}

/// What a new segment carries over from the old one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tail {
    /// Only messages before this one.
    pub before: Option<MessageId>,
    /// The first and last instant the carried summary covers, when it was written from the
    /// old segment just now.
    pub span: Option<(i64, i64)>,
}

enum Roll {
    Fresh,
    Unreadable,
    Revoked,
    Settled,
    Rename,
    Material,
    Window,
}

fn collect_memory_ids(ids: &mut HashSet<world::FactId>, text: &str) {
    for id in api::cites::ids(text) {
        if let Some(n) = id.strip_prefix('m').and_then(|n| n.parse::<i64>().ok()) {
            ids.insert(world::FactId(n));
        }
    }
}
