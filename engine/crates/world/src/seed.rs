//! Seeds: the only reason anyone speaks unprompted.
//!
//! Event seeds (a plan falling due) come before daily ones (the user's birthday, a memory
//! about the user worth asking after, the user's recent words hitting his units); within a class
//! whoever has gone longest without talking with the user goes first. At most one person
//! opens per occasion, and four experience limits hold on every tier. A seed held back
//! stays undelivered for the next chance.
//!
//! Retrieval is the caller's: hits arrive as person lists with the chunk ids that matched.

use rusqlite::{Connection, OptionalExtension};

use crate::channel::{self, Channel};
use crate::clock::{self, Now};
use crate::fact::{self, Audience, Subject};
use crate::params::{Pace, QuietHours, Seed as SeedParams, Session as SessionParams};
use crate::quota::{self, Band};
use crate::session::{self, Budget, Cause};
use crate::types::{ChannelId, FactId, FactKind, MessageId, Mode, PersonId};
use crate::{Result, away, bond, message, settings};

/// What a seed is, with what it points at.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SeedKind {
    /// A plan fell due. Also thaws a frozen person.
    Plan(FactId),
    /// The user's birthday, in this local year.
    Birthday(i32),
    /// The newest memory about the user he can see, not yet used as a seed.
    Memory(FactId),
    /// The user's recent words (this message) hit his units.
    Words(MessageId),
    /// He has not talked with the user for a while, or the group has been silent: he
    /// drops by with nothing in particular to say. Today's date as `yyyymmdd`, and the
    /// group when it is a group he speaks in (so a visit there and a visit to the user's
    /// direct chat on the same day are two seeds).
    Visit(i32, Option<ChannelId>),
}

impl SeedKind {
    pub fn is_event(&self) -> bool {
        matches!(self, Self::Plan(_))
    }

    fn encode(&self) -> (&'static str, String) {
        match self {
            Self::Plan(f) => ("plan", f.0.to_string()),
            Self::Birthday(y) => ("birthday", y.to_string()),
            Self::Memory(f) => ("memory", f.0.to_string()),
            Self::Words(m) => ("words", m.0.to_string()),
            Self::Visit(d, None) => ("visit", d.to_string()),
            Self::Visit(d, Some(g)) => ("visit", format!("{d}:{}", g.0)),
        }
    }
}

/// The user's recent words hitting a person's units (daily seed), found by the caller's
/// retrieval over [`message::user_words_seen_by`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordsHit {
    pub person: PersonId,
    pub message: MessageId,
    pub material: Vec<String>,
}

/// A seed that could open, before the limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub person: PersonId,
    pub kind: SeedKind,
    /// Chunk ids for the opening's attachment.
    pub material: Vec<String>,
    /// People the seed involves besides him (the other participants of the channel a
    /// plan was made in).
    pub involved: Vec<PersonId>,
    /// A channel the seed belongs to (an agreement, user message or visit).
    pub origin: Option<ChannelId>,
    pub last_seen: Option<i64>,
}

/// The retrieval-dependent part of "where it opens": does a group's topic match the seed
/// (its retrieval overlapping the seed's hits)? The caller implements it over its index.
pub trait TopicMatch {
    fn matches(&self, seed: &Candidate, group: &Channel) -> bool;
}

/// No topic matching: groups are chosen by members alone.
pub struct NoTopic;

impl TopicMatch for NoTopic {
    fn matches(&self, _: &Candidate, _: &Channel) -> bool {
        false
    }
}

/// A planned opening: the call the agent makes. The seed is recorded as delivered only
/// once the agent reports the message ([`delivered`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub person: PersonId,
    pub channel: ChannelId,
    pub kind: SeedKind,
    pub material: Vec<String>,
    /// The fact the seed is about (plan, memory).
    pub fact: Option<FactId>,
}

/// Why nobody opens now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// There is no seed.
    NoSeed,
    QuietHours,
    /// The user wrote somewhere within `session.idle_timeout`.
    InConversation,
    /// The quota band is not open: unprompted speech is off.
    Quota,
    /// the tier's `daily_total` reached.
    DailyTotal,
    /// Every candidate is at `seed.per_agent_day` or has nowhere to open.
    PerAgent,
    /// The last opening, whoever's, was less than the tier's `gap_min` ago.
    TooSoon,
    /// The part of the waking day now is in has no slot to use: its slot has not come
    /// yet, or the part has its opening already.
    NotYet,
    /// The user is away: nothing comes to him.
    Away,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    Open(Opening),
    Held(Held),
}

/// When seeds are evaluated.
pub enum Occasion<'a> {
    /// The user opened the app or came back: daily seeds and every backlogged event.
    Presence { words: &'a [WordsHit] },
    /// Something happened (a plan fell due): event seeds only.
    Event,
}

fn last_seen(conn: &Connection, p: &PersonId) -> Result<Option<i64>> {
    Ok(bond::user_bond(conn, p)?.last_seen)
}

fn used(conn: &Connection, person: Option<&PersonId>, kind: &SeedKind) -> Result<bool> {
    let (k, r) = kind.encode();
    Ok(conn
        .query_row(
            "SELECT 1 FROM seed WHERE kind = ?1 AND ref = ?2 AND delivered_at IS NOT NULL
             AND (?3 IS NULL OR person = ?3) LIMIT 1",
            (k, r, person),
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Plans due now, as seeds for the one person each is with. The disabled are
/// skipped; frozen people count (a due plan is a trigger).
fn plan_candidates(conn: &Connection, now: i64) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for f in fact::due_plans(conn, now)? {
        let reach = fact::audience_persons(conn, &f.audience)?.unwrap_or_default();
        let reach = bond::filter_disabled(conn, reach)?;
        let pick = |p: Option<&PersonId>| p.filter(|p| reach.contains(p)).cloned();
        let about = match &f.subject {
            Some(Subject::Person(p)) => Some(p),
            _ => None,
        };
        let person = pick(f.author.person())
            .or_else(|| pick(about))
            .or_else(|| reach.first().cloned());
        let Some(person) = person else { continue };
        let origin = match f.audience {
            Audience::Participants(c) => Some(c),
            _ => None,
        };
        out.push(Candidate {
            last_seen: last_seen(conn, &person)?,
            involved: reach.iter().filter(|p| **p != person).cloned().collect(),
            person,
            kind: SeedKind::Plan(f.id),
            material: Vec::new(),
            origin,
        });
    }
    Ok(out)
}

/// The daily seeds for every enabled person.
fn daily_candidates(
    conn: &Connection,
    now: Now,
    words: &[WordsHit],
    pace: &Pace,
) -> Result<Vec<Candidate>> {
    let enabled = bond::enabled(conn)?;
    let today = now.local_date();
    let birthday = settings::user_birthday(conn)?.filter(|b| *b == today.month_day());
    let mut out = Vec::new();
    for p in &enabled {
        let mut push = |kind: SeedKind, material: Vec<String>| -> Result<()> {
            out.push(Candidate {
                person: p.clone(),
                kind,
                material,
                involved: Vec::new(),
                origin: None,
                last_seen: last_seen(conn, p)?,
            });
            Ok(())
        };
        if birthday.is_some() && !used(conn, Some(p), &SeedKind::Birthday(today.year))? {
            push(SeedKind::Birthday(today.year), Vec::new())?;
        }
        let mut memory = None;
        for f in fact::visible_to_person(conn, p)?.into_iter().rev() {
            if f.kind != FactKind::Fact || f.subject != Some(Subject::User) {
                continue;
            }
            let k = SeedKind::Memory(f.id);
            if !used(conn, None, &k)? {
                memory = Some(k);
                break;
            }
        }
        if let Some(k) = memory {
            push(k, Vec::new())?;
        }
    }
    out.extend(visit_candidates(conn, &enabled, now, pace)?);
    for w in words {
        if !enabled.contains(&w.person) {
            continue;
        }
        // Only words he could have heard: the user's, in a channel he takes part in.
        let Some(m) = message::heard_words(conn, &w.person, w.message)? else {
            continue;
        };
        let kind = SeedKind::Words(w.message);
        if !used(conn, Some(&w.person), &kind)? {
            out.push(Candidate {
                person: w.person.clone(),
                kind,
                material: w.material.clone(),
                involved: Vec::new(),
                origin: Some(m.channel),
                last_seen: last_seen(conn, &w.person)?,
            });
        }
    }
    Ok(out)
}

/// Visits: an enabled person the user has not talked with for the tier's `visit_days` (and
/// who has not opened for that long) may drop by; a member of an enabled group silent
/// for the tier's `group_quiet_hours` may speak in it. They have nothing to say, so they come
/// after every seed that has.
fn visit_candidates(
    conn: &Connection,
    enabled: &[PersonId],
    now: Now,
    pace: &Pace,
) -> Result<Vec<Candidate>> {
    let d = now.local_date();
    let day = d.year * 10_000 + i32::from(d.month) * 100 + i32::from(d.day);
    let away = now.ms - i64::from(pace.visit_days) * clock::DAY_MS;
    let quiet = now.ms - i64::from(pace.group_quiet_hours) * clock::HOUR_MS;
    let mut out = Vec::new();
    for p in enabled {
        let seen = last_seen(conn, p)?;
        let candidate = |origin: Option<ChannelId>| Candidate {
            person: p.clone(),
            kind: SeedKind::Visit(day, origin),
            material: Vec::new(),
            involved: Vec::new(),
            origin,
            last_seen: seen,
        };
        for g in channel::enabled_groups_of(conn, p)? {
            let silent = message::last(conn, g.id)?.is_none_or(|m| m.at <= quiet);
            if silent && !g.archived {
                out.push(candidate(Some(g.id)));
            }
        }
        if seen.is_none_or(|t| t <= away) && own_count(conn, p, away, now.ms)? == 0 {
            out.push(candidate(None));
        }
    }
    Ok(out)
}

/// The ordering rule: events first, a visit last (one in a group before one in a direct
/// chat), and within each whoever has gone longest without talking with the user (never =
/// longest). Ties break by person, then
/// seed, for determinism.
pub fn order(candidates: &mut [Candidate]) {
    let key = |c: &Candidate| {
        (
            !c.kind.is_event(),
            matches!(c.kind, SeedKind::Visit(..)),
            c.origin.is_none() || matches!(c.kind, SeedKind::Words(_)),
            c.last_seen.unwrap_or(i64::MIN),
        )
    };
    candidates.sort_by(|a, b| {
        key(a)
            .cmp(&key(b))
            .then_with(|| (&a.person, &a.kind, a.origin).cmp(&(&b.person, &b.kind, b.origin)))
    });
}

/// Every candidate for the occasion, ordered.
pub fn candidates(
    conn: &Connection,
    occasion: &Occasion<'_>,
    now: Now,
    pace: &Pace,
) -> Result<Vec<Candidate>> {
    let mut out = plan_candidates(conn, now.ms)?;
    if let Occasion::Presence { words } = occasion {
        out.extend(daily_candidates(conn, now, words, pace)?);
    }
    order(&mut out);
    Ok(out)
}

/// When the newest unprompted opening was delivered.
pub fn last_opening(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT max(delivered_at) FROM seed", [], |r| r.get(0))?)
}

/// The waking day cut into `total` equal parts, each holding one slot at a place drawn
/// from the date (and `salt`, so two kinds of slot do not fall together), so what is
/// spread over the day does not come together.
pub struct Slots {
    /// Minutes into the waking day.
    since: u32,
    part: u32,
    total: u32,
    len: u32,
    day: u64,
    salt: u64,
}

impl Slots {
    pub fn new(quiet: Option<&QuietHours>, now: Now, total: u32, salt: u64) -> Self {
        let (start, len) = clock::waking_window(quiet);
        let total = total.max(1);
        let d = now.local_date();
        Self {
            since: (now.local_minute() + 1440 - start) % 1440,
            part: (len / total).max(1),
            total,
            len,
            day: u64::from(d.year.unsigned_abs()) * 400
                + u64::from(d.month) * 31
                + u64::from(d.day),
            salt,
        }
    }

    /// Minutes into the waking day at which slot `i` comes.
    pub fn at(&self, i: u32) -> u32 {
        let mix = (self.day * 31 + u64::from(i) + 1 + self.salt * 1000)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.part * i + u32::try_from((mix >> 33) % u64::from(self.part)).unwrap_or(0)
    }

    /// How many slots have come by now.
    pub fn due(&self) -> u32 {
        (0..self.total)
            .filter(|i| self.at(*i) <= self.since)
            .count() as u32
    }

    /// The part of the day now is in, as `[from, to)` instants, and whether its slot has
    /// come. The last part runs to the end of the waking day.
    pub fn current(&self, now: Now) -> (i64, i64, bool) {
        let i = (self.since / self.part).min(self.total - 1);
        let minute = now.ms - now.ms.rem_euclid(clock::MINUTE_MS);
        let from = minute - i64::from(self.since - self.part * i) * clock::MINUTE_MS;
        let end = if i + 1 == self.total {
            self.len
        } else {
            self.part * (i + 1)
        };
        let to = from + i64::from(end - self.part * i) * clock::MINUTE_MS;
        (from, to, self.at(i) <= self.since)
    }

    /// The instant the waking day (the one `now` is in) began.
    fn start(&self, now: Now) -> i64 {
        now.ms - now.ms.rem_euclid(clock::MINUTE_MS) - i64::from(self.since) * clock::MINUTE_MS
    }

    /// How many slots came after `since` and by now: what a stretch away spent.
    pub fn passed_since(&self, now: Now, since: i64) -> u32 {
        let start = self.start(now);
        (0..self.total)
            .filter(|i| {
                self.at(*i) <= self.since
                    && start + i64::from(self.at(*i)) * clock::MINUTE_MS > since
            })
            .count() as u32
    }

    /// The end of the part now is in, when its slot came after `since`: that part's slot
    /// was spent away.
    pub fn part_spent_since(&self, now: Now, since: i64) -> Option<i64> {
        let i = (self.since / self.part).min(self.total - 1);
        let came = self.start(now) + i64::from(self.at(i)) * clock::MINUTE_MS;
        (self.at(i) <= self.since && came > since).then(|| self.current(now).1)
    }
}

/// Unprompted openings delivered in `[since, now]`, optionally for one person.
pub fn delivered_count(
    conn: &Connection,
    person: Option<&PersonId>,
    since: i64,
    now: i64,
) -> Result<u32> {
    Ok(conn.query_row(
        "SELECT count(*) FROM seed WHERE delivered_at BETWEEN ?1 AND ?2 AND (?3 IS NULL OR person = ?3)",
        (since, now, person),
        |r| r.get(0),
    )?)
}

/// Unprompted openings of `person` in `[since, now]` that spend his own budget: every one
/// except a visit to a group, which has a budget of its own (see `group_count`).
pub fn own_count(conn: &Connection, person: &PersonId, since: i64, now: i64) -> Result<u32> {
    Ok(conn.query_row(
        "SELECT count(*) FROM seed WHERE person = ?3 AND delivered_at BETWEEN ?1 AND ?2
           AND NOT (kind = 'visit'
                    AND channel IN (SELECT id FROM channel WHERE kind = 'group'))",
        (since, now, person),
        |r| r.get(0),
    )?)
}

/// Visits `person` made to group `group` in `[since, now]`.
fn group_count(
    conn: &Connection,
    person: &PersonId,
    group: ChannelId,
    since: i64,
    now: i64,
) -> Result<u32> {
    Ok(conn.query_row(
        "SELECT count(*) FROM seed WHERE person = ?3 AND channel = ?4 AND kind = 'visit'
           AND delivered_at BETWEEN ?1 AND ?2",
        (since, now, person, group),
        |r| r.get(0),
    )?)
}

/// Whether the user is in a conversation: he wrote somewhere within the idle timeout.
pub fn in_conversation(conn: &Connection, now: i64, session: &SessionParams) -> Result<bool> {
    Ok(message::last_user_message_at(conn)?.is_some_and(|t| now - t < session.idle_timeout_ms()))
}

/// Return a user's words only in the conversation they came from, or when
/// speaking privately with a person who heard them. The agent calls this again
/// after acquiring the turn lock, before appending anything to the model log.
pub fn opening_words(conn: &Connection, opening: &Opening) -> Result<Option<String>> {
    let SeedKind::Words(id) = opening.kind else {
        return Ok(None);
    };
    let Some(source) = message::heard_words(conn, &opening.person, id)? else {
        return Ok(None);
    };
    let target = channel::get(conn, opening.channel)?;
    if !target.is_open()
        || (target.id != source.channel && target.person() != Some(&opening.person))
    {
        return Ok(None);
    }
    // Even a direct conversation may have a temporary guest.
    let listeners = channel::participants(conn, source.channel)?;
    if target
        .participants
        .iter()
        .any(|who| !listeners.contains(who))
    {
        return Ok(None);
    }
    Ok(Some(source.text))
}

/// Where a candidate opens: an enabled group he is in that the seed matches (everyone
/// it involves is there, or its topic matches), else his direct channel, which needs him
/// enabled unless the seed is a due plan. `None`: nowhere.
fn place(conn: &Connection, c: &Candidate, topic: &dyn TopicMatch) -> Result<Option<ChannelId>> {
    for g in channel::enabled_groups_of(conn, &c.person)? {
        // A topical overlap is not permission to quote a message in another
        // room. Even the speaker's own private words must stay in that DM.
        if matches!(c.kind, SeedKind::Words(_)) {
            if Some(g.id) == c.origin && topic.matches(c, &g) {
                return Ok(Some(g.id));
            }
            continue;
        }
        let members = g.persons();
        let all_there = !c.involved.is_empty() && c.involved.iter().all(|p| members.contains(p));
        if Some(g.id) == c.origin || all_there || topic.matches(c, &g) {
            if let SeedKind::Plan(id) | SeedKind::Memory(id) = c.kind
                && !fact::shared_visible(conn, g.id)?.iter().any(|f| f.id == id)
            {
                continue;
            }
            return Ok(Some(g.id));
        }
    }
    let mode = bond::mode(conn, &c.person)?;
    let may =
        mode == Mode::Enabled || (mode == Mode::Frozen && matches!(c.kind, SeedKind::Plan(_)));
    if !may {
        return Ok(None);
    }
    Ok(Some(channel::direct(conn, &c.person)?))
}

/// Everything [`plan`] needs besides the database.
pub struct Limits<'a> {
    pub seed: &'a SeedParams,
    /// What the user's tier sets of the pacing ([`Pacing::get`](crate::params::Pacing::get)).
    pub pace: &'a Pace,
    pub session: &'a SessionParams,
    /// The current quota status ([`quota::status`]); on the tier without windows it is
    /// always open, so only the experience limits apply.
    pub quota: &'a quota::Status,
}

/// Pick at most one opening for this occasion, or say why nobody opens.
pub fn plan(
    conn: &Connection,
    occasion: &Occasion<'_>,
    now: Now,
    limits: &Limits<'_>,
    topic: &dyn TopicMatch,
) -> Result<Planned> {
    if away::is_away(conn)? {
        return Ok(Planned::Held(Held::Away));
    }
    fact::lapse_overdue(conn, now.ms, limits.seed.lapse_ms())?;
    let all = candidates(conn, occasion, now, limits.pace)?;
    if all.is_empty() {
        return Ok(Planned::Held(Held::NoSeed));
    }
    if limits.quota.band != Band::Open {
        return Ok(Planned::Held(Held::Quota));
    }
    if settings::quiet_hours(conn, limits.seed)?.is_some_and(|q| clock::in_quiet_hours(&q, now)) {
        return Ok(Planned::Held(Held::QuietHours));
    }
    if in_conversation(conn, now.ms, limits.session)? {
        return Ok(Planned::Held(Held::InConversation));
    }
    let day = now.local_day_start();
    // Slots that passed while he was away count as used.
    let today = delivered_count(conn, None, day, now.ms)? + away::spent_slots(conn, now)?;
    if today >= limits.pace.daily_total {
        return Ok(Planned::Held(Held::DailyTotal));
    }
    // The part of the waking day now is in: one opening to it, from its slot on, and one
    // word in a group besides. A part that went by without is not made up for.
    let mut spots = Spots::open();
    if matches!(occasion, Occasion::Presence { .. }) {
        if clock::too_soon(last_opening(conn)?, now.ms, limits.pace.gap_min) {
            return Ok(Planned::Held(Held::TooSoon));
        }
        let quiet = settings::quiet_hours(conn, limits.seed)?;
        let (from, to, come) =
            Slots::new(quiet.as_ref(), now, limits.pace.daily_total, 0).current(now);
        if !come || away::visit_slot_spent(conn, now)? {
            return Ok(Planned::Held(Held::NotYet));
        }
        spots = Spots::of_part(conn, from, to)?;
        if spots.direct && spots.group {
            return Ok(Planned::Held(Held::NotYet));
        }
    }
    let mut waits = false;
    for c in all {
        // A member speaking up in a quiet group draws on the group's budget (one a day
        // per member and group; the group's own silence gates the rest), so the people
        // the user talks with most do not spend their one opening a day in direct chats
        // and leave the group mute.
        let channel = if let SeedKind::Visit(_, Some(group)) = c.kind {
            if spots.group {
                waits = true;
                continue;
            }
            if group_count(conn, &c.person, group, day, now.ms)? >= limits.seed.per_agent_day {
                continue;
            }
            group
        } else {
            if own_count(conn, &c.person, day, now.ms)? >= limits.seed.per_agent_day {
                continue;
            }
            let Some(channel) = place(conn, &c, topic)? else {
                continue;
            };
            if spots.direct {
                waits = true;
                continue;
            }
            channel
        };
        let fact = match c.kind {
            SeedKind::Plan(f) | SeedKind::Memory(f) => Some(f),
            _ => None,
        };
        return Ok(Planned::Open(Opening {
            person: c.person,
            channel,
            kind: c.kind,
            material: c.material,
            fact,
        }));
    }
    Ok(Planned::Held(if waits {
        Held::NotYet
    } else {
        Held::PerAgent
    }))
}

/// What the part of the waking day now is in has used. A word in a group has a spot of its
/// own: it is held by the group's silence and the member's budget there, so the many
/// seeds of the direct chats cannot crowd it out; both count in the day's total.
struct Spots {
    direct: bool,
    group: bool,
}

impl Spots {
    fn open() -> Self {
        Self {
            direct: false,
            group: false,
        }
    }

    /// Openings delivered in `[from, to)`.
    fn of_part(conn: &Connection, from: i64, to: i64) -> Result<Self> {
        let group: u32 = conn.query_row(
            "SELECT count(*) FROM seed WHERE delivered_at >= ?1 AND delivered_at < ?2
               AND kind = 'visit' AND channel IN (SELECT id FROM channel WHERE kind = 'group')",
            (from, to),
            |r| r.get(0),
        )?;
        let all: u32 = conn.query_row(
            "SELECT count(*) FROM seed WHERE delivered_at >= ?1 AND delivered_at < ?2",
            (from, to),
            |r| r.get(0),
        )?;
        Ok(Self {
            direct: all > group,
            group: group > 0,
        })
    }
}

/// The agent made the opening call and stored `message`: the seed is used, so the same
/// thing is brought up once. A due plan is marked raised and, for a frozen
/// person, thaws him for one session in which he may answer the user's reply.
pub fn delivered(conn: &Connection, opening: &Opening, message: MessageId, now: i64) -> Result<()> {
    crate::atomic(conn, |conn| {
        let (k, r) = opening.kind.encode();
        conn.execute(
            "INSERT INTO seed(person, kind, ref, created_at, delivered_at, channel, message, material)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)
             ON CONFLICT(person, kind, ref) DO UPDATE SET
                 delivered_at = excluded.delivered_at, channel = excluded.channel,
                 message = excluded.message",
            (
                &opening.person,
                k,
                &r,
                now,
                opening.channel,
                message,
                serde_json::to_string(&opening.material)?,
            ),
        )?;
        let cause = match opening.kind {
            SeedKind::Plan(f) => {
                // The person opened with it as the reason: it is raised, and stays open
                // until the talk settles it.
                fact::raise(conn, f)?;
                Cause::Plan
            }
            _ => Cause::Opening,
        };
        session::open(
            conn,
            opening.channel,
            &opening.person,
            Budget::User,
            cause,
            now,
        )?;
        Ok(())
    })
}

/// Remember the opening records before deleting a reply for regeneration.
/// The foreign key clears their message links as soon as the message goes away.
pub fn for_message(conn: &Connection, message: MessageId) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached("SELECT id FROM seed WHERE message = ?1 ORDER BY id")?;
    let rows = stmt.query_map([message], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Rebuild the reason for an opening from its structured record, even
/// after withdrawing the message has cleared the foreign key. The caller
/// must check memory and quotation visibility again at delivery time.
pub fn delivered_opening(
    conn: &Connection,
    id: i64,
    channel: ChannelId,
    person: &PersonId,
) -> Result<Option<Opening>> {
    let row = conn.query_row(
        "SELECT kind, ref, material FROM seed WHERE id=?1 AND channel=?2 AND person=?3 AND delivered_at IS NOT NULL",
        (id,channel,person),
        |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?))
    ).optional()?;
    let Some((kind, reference, material)) = row else {
        return Ok(None);
    };
    let invalid = || crate::Error::Invalid("invalid opening reference".into());
    let number = || reference.parse::<i64>().map_err(|_| invalid());
    let kind = match kind.as_str() {
        "plan" => SeedKind::Plan(FactId(number()?)),
        "memory" => SeedKind::Memory(FactId(number()?)),
        "words" => SeedKind::Words(MessageId(number()?)),
        "birthday" => SeedKind::Birthday(reference.parse().map_err(|_| invalid())?),
        "visit" => {
            let (day, group) = match reference.split_once(':') {
                Some((day, group)) if group == channel.0.to_string() => (day, Some(channel)),
                Some(_) => return Err(invalid()),
                None => (reference.as_str(), None),
            };
            SeedKind::Visit(day.parse().map_err(|_| invalid())?, group)
        }
        _ => return Ok(None),
    };
    let fact = match kind {
        SeedKind::Plan(id) | SeedKind::Memory(id) => Some(id),
        _ => None,
    };
    Ok(Some(Opening {
        person: person.clone(),
        channel,
        kind,
        fact,
        material: serde_json::from_str(&material)?,
    }))
}

/// Link the openings of a removed reply to its replacement, or to the restored
/// original if regeneration failed. Leave newer deliveries untouched.
pub fn relink(conn: &Connection, ids: &[i64], message: MessageId) -> Result<()> {
    if !ids.is_empty() {
        conn.execute(
            "UPDATE seed SET message = ?2
             WHERE id IN (SELECT value FROM json_each(?1)) AND message IS NULL
               AND channel = (SELECT channel FROM message WHERE id = ?2)",
            (serde_json::to_string(ids)?, message),
        )?;
    }
    Ok(())
}

/// A delivered opening, for the digest's "came by".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Visit {
    pub person: PersonId,
    pub channel: ChannelId,
    pub message: MessageId,
    pub at: i64,
}

/// Delivered openings whose message the user has not read.
pub fn unread_visits(conn: &Connection) -> Result<Vec<Visit>> {
    let mut stmt = conn.prepare(
        "SELECT s.person, s.channel, s.message, s.delivered_at FROM seed s
         JOIN channel c ON c.id = s.channel
         WHERE s.delivered_at IS NOT NULL AND s.message IS NOT NULL AND c.deleted_at IS NULL
           AND (c.read_up_to IS NULL OR c.read_up_to < s.message)
         ORDER BY s.delivered_at",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Visit {
            person: r.get(0)?,
            channel: r.get(1)?,
            message: r.get(2)?,
            at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact::NewFact;
    use crate::params::{Params, Quota};
    use crate::testing::*;
    use crate::types::{Actor, Origin, Tier};

    struct Env {
        seed: SeedParams,
        pace: Pace,
        session: SessionParams,
        quota: quota::Status,
    }

    impl Env {
        fn new(w: &Connection) -> Self {
            Self {
                seed: SeedParams::default(),
                pace: Pace::default(),
                session: SessionParams::default(),
                quota: quota::status(w, Tier::Middle, T0, &Quota::default()).unwrap(),
            }
        }

        fn limits(&self) -> Limits<'_> {
            Limits {
                seed: &self.seed,
                pace: &self.pace,
                session: &self.session,
                quota: &self.quota,
            }
        }
    }

    fn enable(w: &Connection, ps: &[&str]) {
        for x in ps {
            bond::set_mode(w, &p(x), Mode::Enabled).unwrap();
        }
    }

    fn memory_about_user(w: &Connection, person: &str, text: &str, at: i64) -> FactId {
        let c = channel::direct(w, &p(person)).unwrap();
        fact::write(
            w,
            &NewFact::new(
                Actor::Person(p(person)),
                Audience::Participants(c),
                FactKind::Fact,
                text,
            )
            .subject(Subject::User),
            at,
        )
        .unwrap()
        .id()
    }

    /// The first minute from `ms` on at which the slot of the part of the waking day it is
    /// in has come.
    fn ready(ms: i64) -> Now {
        let quiet = SeedParams::default().quiet_hours;
        let total = Pace::default().daily_total;
        let mut t = ms;
        while !Slots::new(Some(&quiet), at(t), total, 0).current(at(t)).2 {
            t += clock::MINUTE_MS;
        }
        at(t)
    }

    fn presence(w: &Connection, env: &Env, now: Now) -> Planned {
        plan(
            w,
            &Occasion::Presence { words: &[] },
            now,
            &env.limits(),
            &NoTopic,
        )
        .unwrap()
    }

    fn deliver(w: &Connection, o: &Opening, at: i64) {
        let m = message::append(
            w,
            o.channel,
            &Actor::Person(o.person.clone()),
            "hello",
            None,
            None,
            at,
        )
        .unwrap();
        delivered(w, o, m, at).unwrap();
    }

    #[test]
    fn a_replacement_preserves_the_delivery_in_its_original_channel() {
        let w = world();
        let person = p("a");
        let c = channel::direct(&w, &person).unwrap();
        let opening = Opening {
            channel: c,
            person: person.clone(),
            kind: SeedKind::Birthday(2026),
            material: vec![],
            fact: None,
        };
        deliver(&w, &opening, T0);
        let old = message::last(&w, c).unwrap().unwrap().id;
        let ids = for_message(&w, old).unwrap();
        assert_eq!(ids.len(), 1);
        message::remove(&w, old).unwrap();
        let other = channel::direct(&w, &p("b")).unwrap();
        let wrong = message::append(&w, other, &Actor::User, "elsewhere", None, None, T0).unwrap();
        relink(&w, &ids, wrong).unwrap();
        assert!(for_message(&w, wrong).unwrap().is_empty());
        let new = message::append(&w, c, &Actor::Person(person), "again", None, None, T0).unwrap();
        relink(&w, &ids, new).unwrap();
        assert_eq!(for_message(&w, new).unwrap(), ids);
        assert_eq!(unread_visits(&w).unwrap()[0].message, new);
    }

    #[test]
    fn a_failed_session_open_rolls_back_the_delivery() {
        let w = world();
        let person = p("a");
        let c = channel::direct(&w, &person).unwrap();
        let opening = Opening {
            channel: c,
            person: person.clone(),
            kind: SeedKind::Birthday(2026),
            material: vec![],
            fact: None,
        };
        let id = message::append(&w, c, &Actor::Person(person), "hi", None, None, T0).unwrap();
        w.execute_batch(
            "CREATE TRIGGER deny_session BEFORE INSERT ON session
             BEGIN SELECT RAISE(ABORT, 'unavailable'); END;",
        )
        .unwrap();
        assert!(delivered(&w, &opening, id, T0).is_err());
        assert!(for_message(&w, id).unwrap().is_empty());
    }

    #[test]
    fn nothing_without_a_seed_and_only_enabled_people() {
        let w = world();
        let env = Env::new(&w);
        memory_about_user(&w, "frozen", "likes rain", 1);
        assert_eq!(presence(&w, &env, ready(T0)), Planned::Held(Held::NoSeed));
        enable(&w, &["frozen"]);
        assert!(matches!(presence(&w, &env, ready(T0)), Planned::Open(_)));
    }

    #[test]
    fn events_first_then_longest_unseen() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b", "c"]);
        memory_about_user(&w, "a", "m-a", 1);
        memory_about_user(&w, "b", "m-b", 1);
        bond::touch_user(&w, &p("a"), 10).unwrap();
        bond::touch_user(&w, &p("b"), 5).unwrap();
        let Planned::Open(o) = presence(&w, &env, ready(T0)) else {
            panic!()
        };
        assert_eq!(o.person, p("b"), "b has gone longer without talking");
        let cc = channel::direct(&w, &p("c")).unwrap();
        let due = fact::write(
            &w,
            &NewFact::plan(
                Actor::User,
                Audience::Participants(cc),
                crate::Owner::Both,
                T0 - 1,
                "call back",
            ),
            2,
        )
        .unwrap()
        .id();
        bond::touch_user(&w, &p("c"), 99).unwrap();
        let Planned::Open(o) = presence(&w, &env, ready(T0)) else {
            panic!()
        };
        assert_eq!(
            (o.person.clone(), o.kind.clone()),
            (p("c"), SeedKind::Plan(due))
        );
    }

    #[test]
    fn a_due_commitment_thaws_a_frozen_person_in_his_direct_channel() {
        let w = world();
        let env = Env::new(&w);
        let c = channel::direct(&w, &p("fz")).unwrap();
        let f = fact::write(
            &w,
            &NewFact::plan(
                Actor::User,
                Audience::Participants(c),
                crate::Owner::Both,
                T0 - 1,
                "call back",
            ),
            1,
        )
        .unwrap()
        .id();
        let Planned::Open(o) = plan(&w, &Occasion::Event, at(T0), &env.limits(), &NoTopic).unwrap()
        else {
            panic!()
        };
        assert_eq!((o.person.clone(), o.channel, o.fact), (p("fz"), c, Some(f)));
        assert!(!session::is_thawed(&w, &p("fz")).unwrap());
        deliver(&w, &o, T0);
        assert!(fact::get(&w, f).unwrap().delivered);
        assert!(session::is_thawed(&w, &p("fz")).unwrap());
        assert_eq!(bond::mode(&w, &p("fz")).unwrap(), Mode::Frozen);
        assert_eq!(
            plan(
                &w,
                &Occasion::Event,
                at(T0 + 2 * HOUR),
                &env.limits(),
                &NoTopic
            )
            .unwrap(),
            Planned::Held(Held::NoSeed),
            "brought up once"
        );
        // A disabled person's commitment is never a seed.
        bond::set_mode(&w, &p("off"), Mode::Disabled).unwrap();
        let g = channel::create_group(&w, &[p("fz")], None, Origin::User).unwrap();
        channel::add_participant(&w, g, &Actor::Host).unwrap();
        let _ = g;
    }

    #[test]
    fn only_a_waiting_plan_is_a_seed_and_an_event_or_a_settled_plan_never_is() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a"]);
        bond::touch_user(&w, &p("a"), T0).unwrap();
        let c = channel::direct(&w, &p("a")).unwrap();
        let aud = Audience::Participants(c);
        // An event about the user is not a memory seed; neither is one that ended.
        let event = NewFact::new(
            Actor::Person(p("a")),
            aud.clone(),
            FactKind::Event,
            "fixed the lamp",
        )
        .subject(Subject::User);
        fact::write(&w, &event, 1).unwrap();
        let plan = |text: &str| {
            let new = NewFact::plan(Actor::User, aud.clone(), crate::Owner::Both, T0 - 1, text);
            fact::write(&w, &new, 1).unwrap().id()
        };
        let (done, dropped) = (plan("send it"), plan("call"));
        fact::settle(&w, done, crate::Outcome::Done).unwrap();
        fact::settle(&w, dropped, crate::Outcome::Dropped).unwrap();
        assert_eq!(presence(&w, &env, ready(T0)), Planned::Held(Held::NoSeed));
        let waiting = plan("visit the lab");
        let Planned::Open(o) = presence(&w, &env, ready(T0)) else {
            panic!()
        };
        assert_eq!(o.kind, SeedKind::Plan(waiting));
        deliver(&w, &o, T0);
        assert_eq!(
            fact::get(&w, waiting).unwrap().outcome,
            Some(crate::Outcome::Raised)
        );
        assert!(
            fact::is_open(&fact::get(&w, waiting).unwrap()),
            "raised is still open"
        );
    }

    #[test]
    fn limits_hold_seeds_back_without_losing_them() {
        let w = world();
        let mut env = Env::new(&w);
        enable(&w, &["a"]);
        memory_about_user(&w, "a", "m1", 1);
        // Quiet hours (default 23:00–09:00) at 02:00 UTC.
        let night = at(T0 - 10 * HOUR);
        assert_eq!(presence(&w, &env, night), Planned::Held(Held::QuietHours));
        // In conversation: the user wrote five minutes ago.
        let other = channel::direct(&w, &p("x")).unwrap();
        message::append(&w, other, &Actor::User, "hey", None, None, T0 - 5 * 60_000).unwrap();
        assert_eq!(
            presence(&w, &env, at(T0)),
            Planned::Held(Held::InConversation)
        );
        let later = at(T0 + HOUR);
        let Planned::Open(o) = presence(&w, &env, later) else {
            panic!()
        };
        deliver(&w, &o, later.ms);
        // Per person per day.
        memory_about_user(&w, "a", "m2", 2);
        assert_eq!(
            presence(&w, &env, ready(T0 + 3 * HOUR)),
            Planned::Held(Held::PerAgent)
        );
        // Next local day it goes out: the held seed was kept.
        let Planned::Open(o2) = presence(&w, &env, ready(T0 + DAY)) else {
            panic!()
        };
        assert_eq!(o2.kind, SeedKind::Memory(FactId(2)));
        // Quota band not open.
        env.quota.band = Band::Quiet;
        assert_eq!(
            presence(&w, &env, ready(T0 + DAY)),
            Planned::Held(Held::Quota)
        );
        env.quota.band = Band::Open;
        env.pace.daily_total = 0;
        assert_eq!(
            presence(&w, &env, ready(T0 + DAY)),
            Planned::Held(Held::DailyTotal)
        );
    }

    #[test]
    fn birthday_and_words_are_daily_seeds() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b"]);
        settings::set(&w, settings::USER_BIRTHDAY, "03-10").unwrap();
        let cands = candidates(
            &w,
            &Occasion::Presence { words: &[] },
            at(T0),
            &Pace::default(),
        )
        .unwrap();
        assert_eq!(
            cands
                .iter()
                .filter(|c| matches!(c.kind, SeedKind::Birthday(2026)))
                .count(),
            2
        );
        assert!(
            candidates(&w, &Occasion::Event, at(T0), &Pace::default())
                .unwrap()
                .is_empty(),
            "daily seeds only on presence"
        );
        let next = candidates(
            &w,
            &Occasion::Presence { words: &[] },
            at(T0 + DAY),
            &Pace::default(),
        )
        .unwrap();
        assert!(
            next.iter().all(|c| matches!(c.kind, SeedKind::Visit(..))),
            "no reason left but a visit"
        );

        let ca = channel::direct(&w, &p("a")).unwrap();
        let m = message::append(&w, ca, &Actor::User, "about ships", None, None, 1).unwrap();
        let words = [
            WordsHit {
                person: p("a"),
                message: m,
                material: vec!["u9".into()],
            },
            // b never heard it.
            WordsHit {
                person: p("b"),
                message: m,
                material: vec![],
            },
        ];
        let cands = candidates(
            &w,
            &Occasion::Presence { words: &words },
            at(T0 + DAY),
            &Pace::default(),
        )
        .unwrap();
        let said: Vec<_> = cands
            .iter()
            .filter(|c| !matches!(c.kind, SeedKind::Visit(..)))
            .collect();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].person, p("a"));
        let _ = env;
    }

    #[test]
    fn a_topical_match_cannot_export_private_words_or_words_from_another_group() {
        struct MatchAll;
        impl TopicMatch for MatchAll {
            fn matches(&self, _: &Candidate, _: &Channel) -> bool {
                true
            }
        }
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a"]);
        let dm = channel::direct(&w, &p("a")).unwrap();
        let make_group = |other| {
            let g =
                channel::create_group(&w, &[p("a"), p(other)], Some("tea"), Origin::User).unwrap();
            channel::set_mode(&w, g, Mode::Enabled).unwrap();
            g
        };
        let other = make_group("c");
        let source = make_group("b");
        for ch in [dm, source] {
            let message =
                message::append(&w, ch, &Actor::User, "private tea", None, None, T0 - HOUR)
                    .unwrap();
            let words = [WordsHit {
                person: p("a"),
                message,
                material: vec!["tea".into()],
            }];
            let occasion = Occasion::Presence { words: &words };
            let Planned::Open(mut o) =
                plan(&w, &occasion, ready(T0), &env.limits(), &MatchAll).unwrap()
            else {
                panic!()
            };
            assert_eq!(o.channel, ch);
            assert_eq!(
                opening_words(&w, &o).unwrap().as_deref(),
                Some("private tea")
            );
            o.channel = other;
            assert_eq!(opening_words(&w, &o).unwrap(), None);
            o.channel = ch;
            session::request_join(&w, ch, &p("a"), &p("visitor"), T0).unwrap();
            assert_eq!(opening_words(&w, &o).unwrap(), None);
            session::replied(&w, ch, &p("visitor"), T0 + 1).unwrap();
            assert_eq!(
                opening_words(&w, &o).unwrap().as_deref(),
                Some("private tea")
            );
        }
    }

    #[test]
    fn opens_in_a_matching_enabled_group() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b"]);
        let g = channel::create_group(&w, &[p("a"), p("b")], Some("ships"), Origin::User).unwrap();
        let f = fact::write(
            &w,
            &NewFact::plan(
                Actor::User,
                Audience::Participants(g),
                crate::Owner::Both,
                T0 - 1,
                "meet",
            ),
            1,
        )
        .unwrap()
        .id();
        // The group is frozen: he opens in his direct channel.
        let Planned::Open(o) = plan(&w, &Occasion::Event, at(T0), &env.limits(), &NoTopic).unwrap()
        else {
            panic!()
        };
        assert_ne!(o.channel, g);
        channel::set_mode(&w, g, Mode::Enabled).unwrap();
        let Planned::Open(o) = plan(&w, &Occasion::Event, at(T0), &env.limits(), &NoTopic).unwrap()
        else {
            panic!()
        };
        assert_eq!((o.channel, o.fact), (g, Some(f)));

        struct Ships;
        impl TopicMatch for Ships {
            fn matches(&self, _: &Candidate, g: &Channel) -> bool {
                g.topic.as_deref() == Some("ships")
            }
        }
        memory_about_user(&w, "a", "likes ships", 2);
        fact::mark_delivered(&w, f).unwrap();
        let Planned::Open(o) = presence(&w, &env, ready(T0)) else {
            panic!()
        };
        assert_ne!(
            o.channel, g,
            "a single-person seed does not pick a group by members"
        );
        let Planned::Open(o) = plan(
            &w,
            &Occasion::Presence { words: &[] },
            ready(T0),
            &env.limits(),
            &Ships,
        )
        .unwrap() else {
            panic!()
        };
        assert_ne!(
            o.channel, g,
            "a topic match does not make a private memory public"
        );
        fact::write(
            &w,
            &NewFact::new(Actor::User, Audience::World, FactKind::Fact, "public ships")
                .subject(Subject::User),
            3,
        )
        .unwrap();
        let Planned::Open(o) = plan(
            &w,
            &Occasion::Presence { words: &[] },
            ready(T0),
            &env.limits(),
            &Ships,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(o.channel, g);
    }

    #[test]
    fn an_enabled_person_with_no_other_reason_drops_by_after_days_of_silence() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a"]);
        // Never talked with: he may drop by in his own chat.
        let first = ready(T0);
        let Planned::Open(o) = presence(&w, &env, first) else {
            panic!("a visit")
        };
        assert_eq!(o.person, p("a"));
        assert!(matches!(o.kind, SeedKind::Visit(..)));
        assert_eq!(o.channel, channel::direct(&w, &p("a")).unwrap());
        deliver(&w, &o, first.ms);
        // Not again within `visit_days`, however many occasions come.
        let gap = i64::from(env.pace.visit_days) * DAY;
        assert_eq!(
            presence(&w, &env, ready(T0 + gap - HOUR)),
            Planned::Held(Held::NoSeed)
        );
        // Then he may come again.
        assert!(matches!(
            presence(&w, &env, ready(T0 + gap + HOUR)),
            Planned::Open(_)
        ));
        // Someone the user talked with lately has no reason to come by.
        bond::touch_user(&w, &p("a"), T0 + gap).unwrap();
        assert_eq!(
            presence(&w, &env, ready(T0 + gap + HOUR)),
            Planned::Held(Held::NoSeed)
        );
    }

    #[test]
    fn a_days_openings_spread_over_the_waking_day() {
        let w = world();
        let env = Env::new(&w);
        let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
        enable(&w, &names);
        // A fake clock over two local days, ticking every ten minutes; every tick asks.
        let midnight = T0 - 12 * HOUR;
        let step = 10 * 60_000;
        let mut opened: Vec<i64> = Vec::new();
        let mut t = midnight;
        while t < midnight + 2 * DAY {
            if let Planned::Open(o) = presence(&w, &env, at(t)) {
                deliver(&w, &o, t);
                opened.push(t);
            }
            t += step;
        }
        let gap = i64::from(env.pace.gap_min) * 60_000;
        let quiet = env.seed.quiet_hours.clone();
        assert_eq!(opened.len(), 2 * env.pace.daily_total as usize);
        for pair in opened.windows(2) {
            assert!(pair[1] - pair[0] >= gap, "{pair:?} closer than the gap");
        }
        for ms in &opened {
            assert!(!clock::in_quiet_hours(&quiet, at(*ms)), "{ms} is quiet");
        }
        // The first day: one opening in each fifth of the waking day (09:00 to 23:00).
        let part = 14 * 60 / 5 * 60_000;
        for (i, ms) in opened.iter().take(5).enumerate() {
            let since = ms - midnight - 9 * HOUR;
            assert!((i as i64 * part..(i as i64 + 1) * part).contains(&since));
        }
    }

    #[test]
    fn slots_that_pass_while_away_are_spent_and_nothing_is_released_on_return() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b", "c", "d", "e", "f", "g", "h"]);
        let midnight = T0 - 12 * HOUR;
        let step = 10 * 60_000;
        // Away from 08:00 to 13:59: the first two parts of the day go by.
        let params = Params::default();
        away::begin(&w, midnight + 8 * HOUR).unwrap();
        let mut t = midnight + 8 * HOUR;
        while t < midnight + 14 * HOUR - 60_000 {
            assert_eq!(presence(&w, &env, at(t)), Planned::Held(Held::Away));
            t += step;
        }
        away::end(&w, at(midnight + 14 * HOUR - 60_000), &params)
            .unwrap()
            .unwrap();
        // The rest of the day gives the three parts left, one each, and never two at once.
        let mut opened: Vec<i64> = Vec::new();
        let mut t = midnight + 14 * HOUR;
        while t < midnight + DAY {
            if let Planned::Open(o) = presence(&w, &env, at(t)) {
                deliver(&w, &o, t);
                opened.push(t);
            }
            t += step;
        }
        assert_eq!(opened.len(), 3, "{opened:?}");
        let gap = i64::from(env.pace.gap_min) * 60_000;
        assert!(opened.windows(2).all(|p| p[1] - p[0] >= gap));
        // The next day is whole again.
        let mut next = 0;
        let mut t = midnight + DAY;
        while t < midnight + 2 * DAY {
            if let Planned::Open(o) = presence(&w, &env, at(t)) {
                deliver(&w, &o, t);
                next += 1;
            }
            t += step;
        }
        assert_eq!(next, env.pace.daily_total);
    }

    #[test]
    fn the_lowest_and_the_unlimited_tier_open_as_tabled_and_keep_the_ceilings() {
        let table = crate::params::Pacing::default();
        for (tier, per_day, gap) in [(Tier::Low, 2, 30), (Tier::Ultra, 10, 10)] {
            let w = world();
            let mut env = Env::new(&w);
            env.pace = table.get(tier);
            let names: Vec<String> = (0..14).map(|i| format!("p{i}")).collect();
            enable(&w, &names.iter().map(String::as_str).collect::<Vec<_>>());
            let midnight = T0 - 12 * HOUR;
            let mut opened: Vec<i64> = Vec::new();
            let mut t = midnight;
            while t < midnight + 2 * DAY {
                if let Planned::Open(o) = presence(&w, &env, at(t)) {
                    deliver(&w, &o, t);
                    opened.push(t);
                }
                t += 60_000;
            }
            assert_eq!(opened.len(), 2 * per_day, "{tier:?}");
            assert!(opened.len() <= 2 * crate::params::VISITS_CEILING as usize);
            for pair in opened.windows(2) {
                assert!(pair[1] - pair[0] >= gap * 60_000, "{tier:?}: {pair:?}");
            }
        }
    }

    #[test]
    fn a_visit_comes_after_every_seed_that_has_something_to_say() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b"]);
        // `a` has gone longest unseen; `b` has a memory worth asking after.
        bond::touch_user(&w, &p("b"), 1).unwrap();
        let m = memory_about_user(&w, "b", "likes tea", 1);
        let Planned::Open(o) = presence(&w, &env, ready(T0 + 10 * DAY)) else {
            panic!()
        };
        assert_eq!((o.person, o.kind), (p("b"), SeedKind::Memory(m)));
    }

    #[test]
    fn a_silent_enabled_group_gets_a_word_from_a_member_and_a_busy_one_does_not() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b"]);
        let g = channel::create_group(&w, &[p("a"), p("b")], None, Origin::User).unwrap();
        channel::set_mode(&w, g, Mode::Enabled).unwrap();
        let quiet = i64::from(env.pace.group_quiet_hours) * HOUR;
        message::append(&w, g, &Actor::User, "hi all", None, None, T0 - quiet + HOUR).unwrap();
        // Spoken in lately; the people's own chats are ignored here by their bond.
        bond::touch_user(&w, &p("a"), T0).unwrap();
        bond::touch_user(&w, &p("b"), T0).unwrap();
        assert_eq!(
            presence(&w, &env, ready(T0 + 7 * HOUR)),
            Planned::Open(Opening {
                person: p("a"),
                channel: g,
                kind: SeedKind::Visit(20260310, Some(g)),
                material: Vec::new(),
                fact: None,
            })
        );
        // Archived groups are left alone.
        channel::set_archived(&w, g, true).unwrap();
        assert_eq!(
            presence(&w, &env, ready(T0 + 7 * HOUR)),
            Planned::Held(Held::NoSeed)
        );
        channel::set_archived(&w, g, false).unwrap();
        // Spoken in again, it is no longer silent.
        message::append(
            &w,
            g,
            &Actor::User,
            "more",
            None,
            None,
            T0 + 7 * HOUR - 1000,
        )
        .unwrap();
        assert_eq!(
            presence(&w, &env, ready(T0 + 7 * HOUR)),
            Planned::Held(Held::NoSeed)
        );
    }

    fn part_of(t: i64, total: u32) -> (i64, i64) {
        let quiet = SeedParams::default().quiet_hours;
        let (from, to, _) = Slots::new(Some(&quiet), at(t), total, 0).current(at(t));
        (from, to)
    }

    #[test]
    fn members_who_opened_in_direct_chats_still_open_in_a_silent_group() {
        let w = world();
        let env = Env::new(&w);
        enable(&w, &["a", "b"]);
        let g = channel::create_group(&w, &[p("a"), p("b")], None, Origin::User).unwrap();
        channel::set_mode(&w, g, Mode::Enabled).unwrap();
        let quiet = i64::from(env.pace.group_quiet_hours) * HOUR;
        message::append(&w, g, &Actor::User, "hi all", None, None, T0 - quiet - HOUR).unwrap();
        // Both members spent their one opening of the day on a memory in their own chats,
        // in two parts of the day.
        let mut when = T0;
        let mut last = (0, 0);
        for who in ["a", "b"] {
            memory_about_user(&w, who, "likes tea", 1);
            let now = ready(when);
            let Planned::Open(o) = presence(&w, &env, now) else {
                panic!()
            };
            assert_ne!(o.channel, g);
            deliver(&w, &o, now.ms);
            last = part_of(now.ms, env.pace.daily_total);
            when = now.ms + 3 * HOUR;
        }
        // The part of the second one has its opening, yet the group is not starved by it:
        // a word in a group has a spot of its own.
        let gap = i64::from(env.pace.gap_min) * 60_000;
        let now = at(when - 3 * HOUR + gap);
        assert_eq!(part_of(now.ms, env.pace.daily_total), last, "the same part");
        let Planned::Open(o) = presence(&w, &env, now) else {
            panic!("the group stays mute")
        };
        assert_eq!(o.channel, g);
        assert!(matches!(o.kind, SeedKind::Visit(_, Some(c)) if c == g));
        let first = o.person.clone();
        let spoke = now.ms;
        deliver(&w, &o, spoke);
        // The group is spoken in now: no second word from anyone until it is silent again.
        assert_eq!(
            presence(&w, &env, at(spoke + gap)),
            Planned::Held(Held::NoSeed)
        );
        assert_eq!(
            presence(&w, &env, ready(spoke + quiet - HOUR)),
            Planned::Held(Held::NoSeed)
        );
        // Once it has been silent for the quiet period, and a part with its slot is there,
        // the other member, whose budget in the group is whole, speaks.
        let again = ready(spoke + quiet + 60_000);
        let Planned::Open(o2) = presence(&w, &env, again) else {
            panic!("the next quiet period gives the next word")
        };
        assert_eq!(o2.channel, g);
        if again.local_day_start() == at(spoke).local_day_start() {
            assert_ne!(o2.person, first, "one word a day per member and group");
        }
        // That word did not spend the speaker's budget for direct chats, and a visit to
        // the group and one to the direct chat on the same day are two seeds.
        let day = at(T0).local_day_start();
        assert_eq!(own_count(&w, &o.person, day, T0 + DAY).unwrap(), 1);
        let n: i64 = w
            .query_row("SELECT count(*) FROM seed WHERE kind = 'visit'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
        let direct = Opening {
            channel: channel::direct(&w, &o.person).unwrap(),
            kind: SeedKind::Visit(20260310, None),
            ..o.clone()
        };
        deliver(&w, &direct, T0 + 9 * HOUR);
        let n: i64 = w
            .query_row("SELECT count(*) FROM seed WHERE kind = 'visit'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 2);
    }

    /// Run the planner every minute over `[from, to)`, delivering what it opens.
    fn run(w: &Connection, env: &Env, from: i64, to: i64) -> Vec<i64> {
        let mut opened = Vec::new();
        let mut t = from;
        while t < to {
            if let Planned::Open(o) = presence(w, env, at(t)) {
                deliver(w, &o, t);
                opened.push(t);
            }
            t += 60_000;
        }
        opened
    }

    fn parts_of(opened: &[i64], total: u32) -> Vec<(i64, i64)> {
        opened.iter().map(|t| part_of(*t, total)).collect()
    }

    #[test]
    fn a_save_started_mid_afternoon_gets_no_burst_of_catching_up() {
        let w = world();
        let mut env = Env::new(&w);
        env.pace = crate::params::Pacing::default().get(Tier::Ultra);
        let names: Vec<String> = (0..14).map(|i| format!("p{i}")).collect();
        enable(&w, &names.iter().map(String::as_str).collect::<Vec<_>>());
        // 15:55 on the ultra tier: the waking day (09:00 to 23:00) is ten parts of 84 minutes.
        let midnight = T0 - 12 * HOUR;
        let start = midnight + 15 * HOUR + 55 * 60_000;
        let opened = run(&w, &env, start, midnight + DAY);
        let parts = parts_of(&opened, env.pace.daily_total);
        let mut distinct = parts.clone();
        distinct.dedup();
        assert_eq!(parts, distinct, "never two in a part: {opened:?}");
        // Only the part 15:55 is in (the fifth, 14:36 to 16:00) and the five after it: six at most.
        let first_part = part_of(start, 10).0;
        assert!(parts.iter().all(|(from, _)| *from >= first_part));
        assert!(opened.len() <= 6, "{opened:?}");
        // Nothing waits for the clock: an opening comes only from its part's slot on.
        let quiet = SeedParams::default().quiet_hours;
        for t in &opened {
            let (_, _, come) = Slots::new(Some(&quiet), at(*t), 10, 0).current(at(*t));
            assert!(come);
        }
    }

    #[test]
    fn a_day_the_app_is_open_from_nine_gets_at_most_one_opening_per_part() {
        let w = world();
        let mut env = Env::new(&w);
        env.pace = crate::params::Pacing::default().get(Tier::Ultra);
        let names: Vec<String> = (0..14).map(|i| format!("p{i}")).collect();
        enable(&w, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let midnight = T0 - 12 * HOUR;
        let opened = run(&w, &env, midnight + 9 * HOUR, midnight + DAY);
        let parts = parts_of(&opened, env.pace.daily_total);
        let mut distinct = parts.clone();
        distinct.dedup();
        assert_eq!(parts, distinct, "never two in a part: {opened:?}");
        assert!(opened.len() >= 8 && opened.len() <= 10, "{opened:?}");
        // Spread: no part is skipped for lack of room when the gap is the only obstacle.
        let gap = i64::from(env.pace.gap_min) * 60_000;
        assert!(opened.windows(2).all(|p| p[1] - p[0] >= gap));
    }
}
