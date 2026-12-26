//! Memory: the one writable narrative state.
//!
//! Visibility is a hard filter applied when the candidate set is built: every query here
//! returns exactly the facts a reader may see, never a larger set to be trimmed later.
//! A retracted fact is gone from every reader but still deduplicates future writes, so a
//! deleted error does not come back; it can be restored.

use std::collections::{BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension, Row};

use crate::params::Trust;
use crate::types::{Actor, ChannelId, FactId, FactKind, Outcome, Owner, PersonId};
use crate::{Error, Result, channel, not_found, trust};

/// Who may recall a fact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Audience {
    /// Everyone.
    World,
    /// Whoever takes part in the channel, now or later.
    Participants(ChannelId),
    /// One person's own observation.
    Own(PersonId),
}

impl Audience {
    fn encode(&self) -> (&'static str, Option<String>) {
        match self {
            Self::World => ("world", None),
            Self::Participants(c) => ("participants", Some(c.0.to_string())),
            Self::Own(p) => ("self", Some(p.0.clone())),
        }
    }

    fn decode(kind: &str, reference: Option<String>) -> rusqlite::Result<Self> {
        let bad = || {
            rusqlite::Error::InvalidColumnType(0, "audience".into(), rusqlite::types::Type::Text)
        };
        Ok(match (kind, reference) {
            ("world", None) => Self::World,
            ("participants", Some(r)) => {
                Self::Participants(ChannelId(r.parse().map_err(|_| bad())?))
            }
            ("self", Some(r)) => Self::Own(PersonId(r)),
            _ => return Err(bad()),
        })
    }
}

/// Who a memory is about. A memory about neither carries no subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    User,
    Person(PersonId),
}

impl Subject {
    fn encode(&self) -> String {
        match self {
            Self::User => "user".into(),
            Self::Person(p) => format!("person:{}", p.0),
        }
    }

    fn decode(text: &str) -> Option<Self> {
        match text {
            "user" => Some(Self::User),
            _ => text
                .strip_prefix("person:")
                .filter(|p| !p.is_empty())
                .map(|p| Self::Person(PersonId(p.to_owned()))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub id: FactId,
    pub author: Actor,
    pub audience: Audience,
    pub kind: FactKind,
    pub subject: Option<Subject>,
    /// Who is to do what a plan says; `None` on every other kind.
    pub owner: Option<Owner>,
    pub due: Option<i64>,
    pub delivered: bool,
    /// How a plan stands once raised or ended; `None` while it waits (and on every other
    /// kind).
    pub outcome: Option<Outcome>,
    pub text: String,
    pub retracted: bool,
    pub created_at: i64,
}

/// A fact to write.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFact {
    pub author: Actor,
    pub audience: Audience,
    pub kind: FactKind,
    pub subject: Option<Subject>,
    pub owner: Option<Owner>,
    pub due: Option<i64>,
    pub text: String,
}

impl NewFact {
    pub fn new(author: Actor, audience: Audience, kind: FactKind, text: impl Into<String>) -> Self {
        Self {
            author,
            audience,
            kind,
            subject: None,
            owner: None,
            due: None,
            text: text.into(),
        }
    }

    /// An agreement due at `due` (unix ms), for `owner` to carry out.
    pub fn plan(
        author: Actor,
        audience: Audience,
        owner: Owner,
        due: i64,
        text: impl Into<String>,
    ) -> Self {
        Self {
            owner: Some(owner),
            due: Some(due),
            ..Self::new(author, audience, FactKind::Plan, text)
        }
    }

    pub fn subject(mut self, subject: Subject) -> Self {
        self.subject = Some(subject);
        self
    }
}

/// The outcome of a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    New(FactId),
    /// Same kind, audience and text as an existing fact (live or retracted); nothing was
    /// written. A retracted duplicate stays retracted.
    Duplicate {
        existing: FactId,
        retracted: bool,
    },
}

impl Written {
    pub fn id(self) -> FactId {
        match self {
            Self::New(id) | Self::Duplicate { existing: id, .. } => id,
        }
    }
}

const COLUMNS: &str = "id, author, audience_kind, audience_ref, kind, subject, owner, \
                       due, delivered, outcome, text, retracted, created_at";

fn read(row: &Row<'_>) -> rusqlite::Result<Fact> {
    Ok(Fact {
        id: row.get("id")?,
        author: row.get("author")?,
        audience: Audience::decode(
            &row.get::<_, String>("audience_kind")?,
            row.get("audience_ref")?,
        )?,
        kind: row.get("kind")?,
        subject: Subject::decode(&row.get::<_, String>("subject")?),
        owner: row.get("owner")?,
        due: row.get("due")?,
        delivered: row.get("delivered")?,
        outcome: row.get("outcome")?,
        text: row.get("text")?,
        retracted: row.get("retracted")?,
        created_at: row.get("created_at")?,
    })
}

fn query(conn: &Connection, filter: &str, params: impl rusqlite::Params) -> Result<Vec<Fact>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM fact WHERE {filter} ORDER BY id"
    ))?;
    let rows = stmt.query_map(params, read)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The dedupe form of a text: letters and digits of any script, case-folded. Spacing and
/// punctuation differences do not make a new memory.
pub fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// An existing fact (live or retracted) the new one would repeat.
pub fn find_duplicate(conn: &Connection, new: &NewFact) -> Result<Option<Fact>> {
    let key = normalize(&new.text);
    let (kind, reference) = new.audience.encode();
    let same = query(
        conn,
        "kind = ?1 AND audience_kind = ?2 AND audience_ref IS ?3",
        (new.kind, kind, reference),
    )?;
    // Repeating a plan on another day or with another owner is a new promise.
    // Retractions still suppress an identical extraction of the same occurrence.
    Ok(same.into_iter().find(|f| {
        (new.kind != FactKind::Plan
            || (f.due == new.due && f.owner == new.owner && f.subject == new.subject))
            && normalize(&f.text) == key
    }))
}

/// The share of two texts' character pairs (after [`normalize`]) that they have in
/// common, 0 to 100: pairs in both over pairs in either.
pub fn overlap_percent(a: &str, b: &str) -> u32 {
    let pairs = |t: &str| -> BTreeSet<(char, char)> {
        let chars: Vec<char> = normalize(t).chars().collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (a, b) = (pairs(a), pairs(b));
    let either = a.union(&b).count();
    if either == 0 {
        return 0;
    }
    (a.intersection(&b).count() * 100 / either) as u32
}

/// A live fact by the same author, of the same kind and about the same subject, whose
/// text overlaps the new one by at least `percent` ([`overlap_percent`]): the same thing
/// said again in other words. Retracted facts and other kinds do not count.
pub fn find_similar(conn: &Connection, new: &NewFact, percent: u32) -> Result<Option<Fact>> {
    let same = query(
        conn,
        "kind = ?1 AND author = ?2 AND retracted = 0",
        (new.kind, &new.author),
    )?;
    Ok(same
        .into_iter()
        .find(|f| f.subject == new.subject && overlap_percent(&f.text, &new.text) >= percent))
}

/// Write a fact unless it repeats an existing one, retracted ones included.
pub fn write(conn: &Connection, new: &NewFact, now: i64) -> Result<Written> {
    if normalize(&new.text).is_empty() {
        return Err(Error::Invalid("a memory needs some text".into()));
    }
    if let Audience::Participants(c) = new.audience {
        channel::get(conn, c)?;
    }
    if (new.kind == FactKind::Plan) != (new.owner.is_some() && new.due.is_some())
        || (new.kind != FactKind::Plan && (new.owner.is_some() || new.due.is_some()))
    {
        return Err(Error::Invalid(
            "a plan has an owner and a due time, and nothing else does".into(),
        ));
    }
    if let Some(existing) = find_duplicate(conn, new)? {
        return Ok(Written::Duplicate {
            existing: existing.id,
            retracted: existing.retracted,
        });
    }
    let (audience_kind, audience_ref) = new.audience.encode();
    conn.execute(
        "INSERT INTO fact(author, audience_kind, audience_ref, kind, subject, owner,
                          due, text, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            new.author,
            audience_kind,
            audience_ref,
            new.kind,
            new.subject.as_ref().map_or("none".into(), Subject::encode),
            new.owner,
            new.due,
            new.text.trim(),
            now
        ],
    )?;
    Ok(Written::New(FactId(conn.last_insert_rowid())))
}

pub fn get(conn: &Connection, id: FactId) -> Result<Fact> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM fact WHERE id = ?1"),
        [id],
        read,
    )
    .optional()?
    .ok_or_else(|| not_found("fact", id))
}

/// Delete: gone from retrieval, seeds and every reader; restorable. Retracting a hurt
/// gives back the trust it took.
pub fn retract(conn: &Connection, id: FactId) -> Result<()> {
    crate::atomic(conn, |conn| {
        let f = get(conn, id)?;
        if f.retracted {
            return Ok(());
        }
        conn.execute("UPDATE fact SET retracted = 1 WHERE id = ?1", [id])?;
        if f.kind == FactKind::Hurt {
            trust::undo_hurt(conn, &f)?;
        }
        Ok(())
    })
}

/// Undo a delete. Restoring a hurt takes its trust again.
pub fn restore(conn: &Connection, id: FactId) -> Result<()> {
    crate::atomic(conn, |conn| {
        let f = get(conn, id)?;
        if !f.retracted {
            return Ok(());
        }
        conn.execute("UPDATE fact SET retracted = 0 WHERE id = ?1", [id])?;
        if f.kind == FactKind::Hurt {
            trust::redo_hurt(conn, &f)?;
        }
        Ok(())
    })
}

/// Edit = retract + a new fact by the user with the same kind, audience, subject, owner and
/// due.
/// When the new text repeats an existing fact, that fact is returned (restored if it was
/// deleted: the user wrote it again on purpose).
pub fn edit(conn: &Connection, id: FactId, text: &str, now: i64) -> Result<FactId> {
    crate::atomic(conn, |conn| {
        let old = get(conn, id)?;
        let new = NewFact {
            author: Actor::User,
            audience: old.audience.clone(),
            kind: old.kind,
            subject: old.subject.clone(),
            owner: old.owner,
            due: old.due,
            text: text.to_owned(),
        };
        if normalize(text).is_empty() {
            return Err(Error::Invalid("a memory needs some text".into()));
        }
        retract(conn, id)?;
        match write(conn, &new, now)? {
            Written::New(n) => Ok(n),
            Written::Duplicate { existing, .. } => {
                restore(conn, existing)?;
                Ok(existing)
            }
        }
    })
}

/// Every fact, oldest first; retracted ones only when asked for (the drawer's view).
pub fn all(conn: &Connection, include_retracted: bool) -> Result<Vec<Fact>> {
    if include_retracted {
        query(conn, "1", [])
    } else {
        query(conn, "retracted = 0", [])
    }
}

/// The persons an audience reaches; `None` = everyone.
pub fn audience_persons(conn: &Connection, audience: &Audience) -> Result<Option<Vec<PersonId>>> {
    Ok(match audience {
        Audience::World => None,
        Audience::Own(p) => Some(vec![p.clone()]),
        Audience::Participants(c) => Some(channel::roster(conn, *c)?.persons()),
    })
}

/// Load each channel audience once for an entire page, including deleted
/// groups whose membership is retained for the memories they shared.
pub fn participant_audiences(
    conn: &Connection,
    facts: &[Fact],
) -> Result<HashMap<ChannelId, Vec<PersonId>>> {
    let ids: BTreeSet<_> = facts
        .iter()
        .filter_map(|f| match f.audience {
            Audience::Participants(ch) => Some(ch),
            _ => None,
        })
        .collect();
    let mut out = HashMap::with_capacity(ids.len());
    if ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT c.id, p.participant FROM channel c
         LEFT JOIN channel_participant p ON p.channel = c.id AND p.participant <> 'host'
              AND (c.direct_with IS NULL OR c.direct_with = p.participant)
         WHERE c.id IN (SELECT value FROM json_each(?1)) ORDER BY c.id, p.participant",
    )?;
    let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
    while let Some(row) = rows.next()? {
        let members = out.entry(row.get(0)?).or_insert_with(Vec::new);
        if let Some(person) = row.get::<_, Option<PersonId>>(1)? {
            members.push(person);
        }
    }
    if let Some(id) = ids.iter().find(|&id| !out.contains_key(id)) {
        return Err(not_found("channel", id));
    }
    Ok(out)
}

/// Membership in the audience, independent of the retraction state.
const REACHES_PERSON: &str = "(
    audience_kind = 'world'
    OR (audience_kind = 'self' AND audience_ref = ?1)
    OR (audience_kind = 'participants' AND EXISTS (
        SELECT 1 FROM channel_participant cp JOIN channel c ON c.id = cp.channel
        WHERE cp.channel = CAST(fact.audience_ref AS INTEGER) AND cp.participant = ?1
          AND (c.direct_with IS NULL OR c.direct_with = cp.participant))))";

/// Ended plans remain inspectable in the drawer. Only a kept promise is a memory.
const RECALLABLE: &str =
    "retracted = 0 AND (outcome IS NULL OR outcome NOT IN ('dropped','lapsed'))";

/// Everything a person may recall, anywhere.
pub fn visible_to_person(conn: &Connection, person: &PersonId) -> Result<Vec<Fact>> {
    query(
        conn,
        &format!("{RECALLABLE} AND {REACHES_PERSON}"),
        [person],
    )
}

pub fn can_see(conn: &Connection, person: &PersonId, id: FactId) -> Result<bool> {
    Ok(conn
        .query_row(
            &format!("SELECT 1 FROM fact WHERE id = ?2 AND {RECALLABLE} AND {REACHES_PERSON}"),
            (person, id),
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The material a shared log may carry: facts every person in the channel may recall.
/// A speaker's own observations and memories from rooms the others were not in are not
/// here, so they never enter a log the others read. The host takes no part: it has no
/// memories. A channel with no persons shares only what the world knows.
pub fn shared_visible(conn: &Connection, channel: ChannelId) -> Result<Vec<Fact>> {
    let persons = channel::get(conn, channel)?.persons();
    let Some((first, rest)) = persons.split_first() else {
        return query(
            conn,
            &format!("{RECALLABLE} AND audience_kind = 'world'"),
            [],
        );
    };
    let mut keep: BTreeSet<FactId> = visible_to_person(conn, first)?
        .iter()
        .map(|f| f.id)
        .collect();
    for p in rest {
        let theirs: BTreeSet<FactId> = visible_to_person(conn, p)?.iter().map(|f| f.id).collect();
        keep.retain(|id| theirs.contains(id));
    }
    Ok(visible_to_person(conn, first)?
        .into_iter()
        .filter(|f| keep.contains(&f.id))
        .collect())
}

/// The memory candidates for a speaker's retrieval in a channel, filtered before any
/// ranking. `None` is the maintainer face (the host's search): no memories at all. A
/// person alone with the user sees all he may recall; in a channel others read he gets
/// only [`shared_visible`], because what he retrieves lands in the shared log.
pub fn visible_to(
    conn: &Connection,
    as_person: Option<&PersonId>,
    channel: ChannelId,
) -> Result<Vec<Fact>> {
    let Some(person) = as_person else {
        return Ok(Vec::new());
    };
    let ch = channel::get(conn, channel)?;
    if !ch.has(&Actor::Person(person.clone())) {
        return Err(Error::NotParticipant {
            person: person.clone(),
            channel,
        });
    }
    if ch.persons() == [person.clone()] {
        visible_to_person(conn, person)
    } else {
        shared_visible(conn, channel)
    }
}

/// The audience the harness gives a memory written in a channel (`remember`, wrap-up):
/// whoever takes part there. Never chosen by the model.
pub fn channel_audience(channel: ChannelId) -> Audience {
    Audience::Participants(channel)
}

/// Plans due by `now` and not yet brought up.
pub fn due_plans(conn: &Connection, now: i64) -> Result<Vec<Fact>> {
    query(
        conn,
        "kind = 'plan' AND retracted = 0 AND delivered = 0 AND due IS NOT NULL AND due <= ?1",
        [now],
    )
}

/// Reminders the user has had set that are not yet brought up: plans authored as the user
/// or the host (a person's own come from a wrap-up and are not counted).
pub fn pending_promises(conn: &Connection) -> Result<usize> {
    Ok(conn.query_row(
        "SELECT count(*) FROM fact
         WHERE kind = 'plan' AND author IN ('user', 'host') AND retracted = 0 AND delivered = 0",
        [],
        |r| r.get(0),
    )?)
}

pub fn mark_delivered(conn: &Connection, id: FactId) -> Result<()> {
    conn.execute("UPDATE fact SET delivered = 1 WHERE id = ?1", [id])?;
    Ok(())
}

/// A plan left the waiting state: raised, ended or lapsed. Also takes it out of the due
/// ones, so a plan that has ended is never raised.
pub fn close(conn: &Connection, id: FactId, outcome: Outcome) -> Result<()> {
    conn.execute(
        "UPDATE fact SET delivered = 1, outcome = ?2 WHERE id = ?1",
        (id, outcome),
    )?;
    Ok(())
}

/// A plan was brought up when due. Only one still waiting is raised: a plan that was settled
/// meanwhile stays as it is.
pub fn raise(conn: &Connection, id: FactId) -> Result<()> {
    conn.execute(
        "UPDATE fact SET delivered = 1, outcome = 'raised' WHERE id = ?1 AND outcome IS NULL",
        [id],
    )?;
    Ok(())
}

/// Whether a plan is still to be settled: not yet raised, or raised and not ended.
pub fn is_open(f: &Fact) -> bool {
    f.kind == FactKind::Plan && !f.retracted && matches!(f.outcome, None | Some(Outcome::Raised))
}

/// Private reminders belong to the person's direct conversation. Seeing
/// a group plan elsewhere does not grant authority to settle it there.
pub fn belongs_here(f: &Fact, channel: ChannelId, partner: Option<&PersonId>) -> bool {
    if f.kind == FactKind::Plan
        && let (Some(p), Some(Subject::Person(subject))) = (partner, &f.subject)
        && p != subject
    {
        return false;
    }
    match &f.audience {
        Audience::Participants(c) => *c == channel,
        Audience::Own(p) => Some(p) == partner,
        Audience::World => false,
    }
}

/// Rank by deadline before limiting. Use the same selection for listing and
/// validation, including promises already raised but still open.
pub fn review_plans(
    conn: &Connection,
    channel: ChannelId,
    person: &PersonId,
    limit: u32,
) -> Result<Vec<Fact>> {
    let ch = channel::get(conn, channel)?;
    let mut plans = visible_to(conn, Some(person), channel)?;
    plans.retain(|f| is_open(f) && belongs_here(f, channel, ch.person()));
    plans.sort_unstable_by_key(|f| (f.due, f.id));
    plans.truncate(limit as usize);
    Ok(plans)
}

/// Settle a plan as `Done` or `Dropped`, from what was said or what the user marked.
/// Returns whether it had been open: only then did the plan change from open to ended, which
/// is what trust counts for a kept promise. Settling again, or a plan that is not one,
/// changes nothing.
pub fn settle(conn: &Connection, id: FactId, outcome: Outcome) -> Result<bool> {
    if !matches!(outcome, Outcome::Done | Outcome::Dropped) {
        return Err(Error::Invalid(
            "a plan is settled as done or dropped".into(),
        ));
    }
    let f = get(conn, id)?;
    if f.kind != FactKind::Plan {
        return Err(Error::Invalid("only a plan can be settled".into()));
    }
    let was_open = is_open(&f);
    if f.outcome != Some(outcome) {
        close(conn, id, outcome)?;
    }
    Ok(was_open)
}

/// The user marks a plan done or dropped. A plan finished while it was open is a kept
/// promise: the person it is with gains the step trust gives a finished plan.
pub fn mark(conn: &Connection, id: FactId, outcome: Outcome, params: &Trust) -> Result<()> {
    crate::atomic(conn, |conn| {
        let f = get(conn, id)?;
        if !settle(conn, id, outcome)? || outcome != Outcome::Done {
            return Ok(());
        }
        let with = match &f.audience {
            Audience::Participants(c) => channel::get(conn, *c)?.person().cloned(),
            Audience::Own(p) => Some(p.clone()),
            Audience::World => None,
        };
        if let Some(p) = with {
            trust::moment(conn, &p, params)?;
        }
        Ok(())
    })
}

/// Plans that fell due more than `grace_ms` ago and were never brought up (the person was
/// away, disabled, or the quiet hours or the quota held every chance) lapse: they are not
/// brought up late. Returns the ones that lapsed.
pub fn lapse_overdue(conn: &Connection, now: i64, grace_ms: i64) -> Result<Vec<Fact>> {
    let overdue = query(
        conn,
        "kind = 'plan' AND retracted = 0 AND delivered = 0 AND due IS NOT NULL AND due <= ?1",
        [now.saturating_sub(grace_ms)],
    )?;
    for f in &overdue {
        close(conn, f.id, Outcome::Lapsed)?;
    }
    Ok(overdue)
}

/// Plans raised and then left open more than `stay_ms` past their time lapse, so the
/// open ones a wrap-up asks about are the recent ones. Returns how many.
pub fn lapse_stale(conn: &Connection, now: i64, stay_ms: i64) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE fact SET outcome = 'lapsed'
         WHERE kind = 'plan' AND retracted = 0 AND outcome = 'raised' AND due <= ?1",
        [now.saturating_sub(stay_ms)],
    )?)
}

/// The drawer's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    All,
    World,
    Own,
    Plan,
    Hurt,
    Deleted,
}

/// Live and deleted totals for the drawer, independent of its active filter.
pub fn counts(conn: &Connection) -> Result<(usize, usize)> {
    let mut statement = conn.prepare_cached(
        "SELECT count(*) FILTER (WHERE retracted = 0), count(*) FILTER (WHERE retracted = 1) FROM fact",
    )?;
    Ok(statement.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?)
}

/// The drawer includes memories about the selected person as well as memories
/// they can recall. Deleted memories are only listed in the deleted scope.
pub fn list(conn: &Connection, scope: Scope, person: Option<&PersonId>) -> Result<Vec<Fact>> {
    let selection = match scope {
        Scope::All => "retracted = 0",
        Scope::Deleted => "retracted = 1",
        Scope::World => "retracted = 0 AND audience_kind = 'world'",
        Scope::Own => "retracted = 0 AND audience_kind = 'self'",
        Scope::Plan => "retracted = 0 AND kind = 'plan'",
        Scope::Hurt => "retracted = 0 AND kind = 'hurt'",
    };
    if let Some(p) = person {
        let filter = format!("{selection} AND (subject = ?2 OR {REACHES_PERSON})");
        query(conn, &filter, (p, Subject::Person(p.clone()).encode()))
    } else {
        query(conn, selection, [])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use crate::types::Origin;

    fn note(audience: Audience, text: &str) -> NewFact {
        NewFact::new(Actor::User, audience, FactKind::Fact, text)
    }

    #[test]
    fn drawer_filters_by_subject_or_audience_without_changing_the_totals() {
        let w = world();
        let ch = channel::direct(&w, &p("amy")).unwrap();
        let shared = write(&w, &note(Audience::Participants(ch), "tea"), 1)
            .unwrap()
            .id();
        let own = note(Audience::Own(p("bob")), "coffee").subject(Subject::Person(p("amy")));
        let about = write(&w, &own, 2).unwrap().id();
        write(&w, &note(Audience::Own(p("bob")), "water"), 3).unwrap();
        let ids = |scope| {
            list(&w, scope, Some(&p("amy")))
                .unwrap()
                .into_iter()
                .map(|f| f.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(Scope::All), [shared, about]);
        assert_eq!(ids(Scope::Own), [about]);
        assert!(ids(Scope::World).is_empty());
        retract(&w, about).unwrap();
        assert_eq!(counts(&w).unwrap(), (2, 1));
        assert_eq!(ids(Scope::Deleted), [about]);
        assert_eq!(ids(Scope::All), [shared]);
    }

    #[test]
    fn a_legacy_visitor_row_does_not_grant_a_direct_channels_audience() {
        let w = world();
        let ch = channel::direct(&w, &p("zed")).unwrap();
        w.execute(
            "INSERT INTO channel_participant(channel,participant) VALUES (?1,'amy')",
            [ch],
        )
        .unwrap();
        let aud = Audience::Participants(ch);
        let id = write(&w, &note(aud.clone(), "private"), 1).unwrap().id();
        let f = get(&w, id).unwrap();
        assert_eq!(channel::get(&w, ch).unwrap().persons(), [p("zed")]);
        assert_eq!(audience_persons(&w, &aud).unwrap().unwrap(), [p("zed")]);
        assert_eq!(participant_audiences(&w, &[f]).unwrap()[&ch], [p("zed")]);
        assert!(!can_see(&w, &p("amy"), id).unwrap());
        assert!(list(&w, Scope::All, Some(&p("amy"))).unwrap().is_empty());
        crate::message::append(&w, ch, &Actor::User, "private", None, None, 1).unwrap();
        assert!(
            crate::message::user_words_seen_by(&w, &p("amy"), 0, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn channel_audiences_keep_deleted_groups_and_skip_the_host() {
        let w = world();
        let group = channel::create_group(&w, &[p("bob"), p("amy")], None, Origin::User).unwrap();
        channel::add_host(&w, group).unwrap();
        for text in ["first", "second"] {
            write(&w, &note(Audience::Participants(group), text), 1).unwrap();
        }
        channel::delete_group(&w, group, 2).unwrap();
        let people = participant_audiences(&w, &all(&w, false).unwrap()).unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[&group], [p("amy"), p("bob")]);
    }

    #[test]
    fn dedupes_against_everything_including_deleted() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let aud = Audience::Participants(c);
        let first = write(&w, &note(aud.clone(), "Likes tea."), 1).unwrap();
        assert!(matches!(first, Written::New(_)));
        assert_eq!(
            write(&w, &note(aud.clone(), "  likes TEA "), 2).unwrap(),
            Written::Duplicate {
                existing: first.id(),
                retracted: false
            }
        );
        retract(&w, first.id()).unwrap();
        assert_eq!(
            write(&w, &note(aud.clone(), "likes tea"), 3).unwrap(),
            Written::Duplicate {
                existing: first.id(),
                retracted: true
            }
        );
        assert!(
            get(&w, first.id()).unwrap().retracted,
            "a deleted error does not come back"
        );
        // Another audience or kind is another memory.
        assert!(matches!(
            write(&w, &note(Audience::World, "likes tea"), 4).unwrap(),
            Written::New(_)
        ));
        restore(&w, first.id()).unwrap();
        assert!(!get(&w, first.id()).unwrap().retracted);
        assert!(write(&w, &note(aud, " . "), 5).is_err());
    }

    #[test]
    fn edit_is_retract_plus_write() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let f = write(
            &w,
            &note(Audience::Participants(c), "old").subject(Subject::User),
            1,
        )
        .unwrap()
        .id();
        let n = edit(&w, f, "new", 2).unwrap();
        assert_ne!(n, f);
        assert!(get(&w, f).unwrap().retracted);
        let nf = get(&w, n).unwrap();
        assert_eq!(
            (nf.text.as_str(), nf.subject, nf.author),
            ("new", Some(Subject::User), Actor::User)
        );
        // Editing back to the deleted text restores it instead of duplicating.
        assert_eq!(edit(&w, n, "old", 3).unwrap(), f);
        assert!(!get(&w, f).unwrap().retracted);
    }

    #[test]
    fn visibility_by_audience() {
        let w = world();
        let g = channel::create_group(&w, &[p("a"), p("b")], None, Origin::User).unwrap();
        let da = channel::direct(&w, &p("a")).unwrap();
        let world_f = write(&w, &note(Audience::World, "w"), 1).unwrap().id();
        let group_f = write(&w, &note(Audience::Participants(g), "g"), 1)
            .unwrap()
            .id();
        let own_a = write(&w, &note(Audience::Own(p("a")), "own"), 1)
            .unwrap()
            .id();
        let direct_a = write(&w, &note(Audience::Participants(da), "d"), 1)
            .unwrap()
            .id();
        let ids = |fs: Vec<Fact>| fs.into_iter().map(|f| f.id).collect::<Vec<_>>();

        assert_eq!(
            ids(visible_to_person(&w, &p("a")).unwrap()),
            [world_f, group_f, own_a, direct_a]
        );
        assert_eq!(
            ids(visible_to_person(&w, &p("b")).unwrap()),
            [world_f, group_f]
        );
        assert_eq!(ids(visible_to_person(&w, &p("c")).unwrap()), [world_f]);
        assert!(can_see(&w, &p("b"), group_f).unwrap());
        assert!(!can_see(&w, &p("b"), own_a).unwrap());

        // Alone with the user he has all of his; in the group only the shared part.
        assert_eq!(
            ids(visible_to(&w, Some(&p("a")), da).unwrap()),
            [world_f, group_f, own_a, direct_a]
        );
        assert_eq!(
            ids(visible_to(&w, Some(&p("a")), g).unwrap()),
            [world_f, group_f]
        );
        assert!(visible_to(&w, None, g).unwrap().is_empty());

        // Joining later is having been brought in: he now recalls the room's memories.
        channel::add_participant(&w, g, &Actor::Person(p("c"))).unwrap();
        assert!(can_see(&w, &p("c"), group_f).unwrap());

        retract(&w, group_f).unwrap();
        assert!(!can_see(&w, &p("a"), group_f).unwrap());
        assert_eq!(
            audience_persons(&w, &Audience::Participants(g)).unwrap(),
            Some(vec![p("a"), p("b"), p("c")])
        );
    }

    fn plan(w: &Connection, by: Actor, aud: Audience, text: &str, due: i64) -> FactId {
        write(w, &NewFact::plan(by, aud, Owner::Both, due, text), 0)
            .unwrap()
            .id()
    }

    #[test]
    fn due_plans_until_delivered() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let f = plan(&w, Actor::User, Audience::Participants(c), "call", 10);
        assert!(due_plans(&w, 9).unwrap().is_empty());
        assert_eq!(due_plans(&w, 10).unwrap()[0].id, f);
        mark_delivered(&w, f).unwrap();
        assert!(due_plans(&w, 99).unwrap().is_empty());
    }

    #[test]
    fn repeated_plans_keep_their_own_due_date_and_owner() {
        let w = world();
        let make = |owner, due| {
            let plan = NewFact::plan(Actor::User, Audience::Own(p("amy")), owner, due, "练琴");
            write(&w, &plan, 0).unwrap().id()
        };
        let today = make(Owner::User, 10);
        close(&w, today, Outcome::Done).unwrap();
        let tomorrow = make(Owner::User, 20);
        assert_ne!(today, tomorrow);
        assert_eq!(make(Owner::User, 20), tomorrow);
        assert_ne!(make(Owner::Both, 20), tomorrow);
        assert_eq!(due_plans(&w, 20).unwrap().len(), 2);
        retract(&w, tomorrow).unwrap();
        assert_eq!(make(Owner::User, 20), tomorrow);
        assert_eq!(due_plans(&w, 20).unwrap().len(), 1);
        assert_ne!(make(Owner::User, 30), tomorrow);
    }

    #[test]
    fn dropped_and_lapsed_plans_remain_in_the_drawer_only() {
        let w = world();
        let a = p("a");
        let g = channel::create_group(&w, &[a.clone(), p("b")], None, Origin::User).unwrap();
        for (text, state) in [
            ("done", Outcome::Done),
            ("raised", Outcome::Raised),
            ("dropped", Outcome::Dropped),
            ("lapsed", Outcome::Lapsed),
        ] {
            let id = plan(&w, Actor::User, Audience::Participants(g), text, 10);
            close(&w, id, state).unwrap();
            assert_eq!(
                can_see(&w, &a, id).unwrap(),
                matches!(state, Outcome::Done | Outcome::Raised)
            );
        }
        assert_eq!(visible_to_person(&w, &a).unwrap().len(), 2);
        assert_eq!(shared_visible(&w, g).unwrap().len(), 2);
        assert_eq!(list(&w, Scope::Plan, Some(&a)).unwrap().len(), 4);
    }

    #[test]
    fn a_plan_needs_its_owner_and_due_and_nothing_else_has_them() {
        let w = world();
        let aud = Audience::World;
        let bare = NewFact::new(Actor::User, aud.clone(), FactKind::Plan, "call");
        assert!(write(&w, &bare, 0).is_err());
        let mut dated = NewFact::new(Actor::User, aud.clone(), FactKind::Event, "called");
        dated.due = Some(5);
        assert!(write(&w, &dated, 0).is_err());
        let mut owned = NewFact::new(Actor::User, aud, FactKind::Fact, "likes tea");
        owned.owner = Some(Owner::User);
        assert!(write(&w, &owned, 0).is_err());
    }

    #[test]
    fn overdue_plans_lapse_and_a_closed_one_keeps_its_outcome() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let make = |text: &str, due: i64| {
            plan(
                &w,
                Actor::Person(p("a")),
                Audience::Participants(c),
                text,
                due,
            )
        };
        let (old, fresh, raised) = (make("old", 10), make("fresh", 90), make("raised", 10));
        close(&w, raised, Outcome::Raised).unwrap();
        let lapsed = lapse_overdue(&w, 100, 50).unwrap();
        assert_eq!(lapsed.iter().map(|f| f.id).collect::<Vec<_>>(), [old]);
        assert_eq!(get(&w, old).unwrap().outcome, Some(Outcome::Lapsed));
        assert_eq!(get(&w, fresh).unwrap().outcome, None);
        assert_eq!(get(&w, raised).unwrap().outcome, Some(Outcome::Raised));
        // Lapsed is no longer due, and a second pass finds nothing.
        assert_eq!(due_plans(&w, 100).unwrap()[0].id, fresh);
        assert!(lapse_overdue(&w, 100, 50).unwrap().is_empty());
        // A raised plan left open long enough lapses too.
        assert_eq!(lapse_stale(&w, 1000, 500).unwrap(), 1);
        assert_eq!(get(&w, raised).unwrap().outcome, Some(Outcome::Lapsed));
        assert_eq!(lapse_stale(&w, 1000, 500).unwrap(), 0);
    }

    #[test]
    fn a_settled_plan_is_never_due_again_and_settling_reports_the_first_time() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let aud = Audience::Participants(c);
        let waiting = plan(&w, Actor::User, aud.clone(), "send it", 10);
        let raised = plan(&w, Actor::User, aud.clone(), "call", 10);
        close(&w, raised, Outcome::Raised).unwrap();
        assert!(is_open(&get(&w, waiting).unwrap()) && is_open(&get(&w, raised).unwrap()));
        assert!(settle(&w, waiting, Outcome::Done).unwrap());
        assert!(settle(&w, raised, Outcome::Dropped).unwrap());
        assert!(due_plans(&w, 99).unwrap().is_empty());
        // Again, or the other way round: nothing is open any more.
        assert!(!settle(&w, waiting, Outcome::Done).unwrap());
        assert!(!settle(&w, waiting, Outcome::Dropped).unwrap());
        assert_eq!(get(&w, waiting).unwrap().outcome, Some(Outcome::Dropped));
        // Only plans settle, and only as done or dropped.
        let note = write(&w, &note(aud, "likes tea"), 0).unwrap().id();
        assert!(settle(&w, note, Outcome::Done).is_err());
        assert!(settle(&w, waiting, Outcome::Lapsed).is_err());
    }

    #[test]
    fn the_user_marking_a_plan_done_is_a_step_of_trust_once() {
        let w = world();
        let a = p("a");
        let c = channel::direct(&w, &a).unwrap();
        let params = Trust::default();
        let first = plan(&w, Actor::User, Audience::Participants(c), "send it", 10);
        let second = plan(&w, Actor::User, Audience::Participants(c), "call", 10);
        let trust_of = || crate::bond::user_bond(&w, &a).unwrap().trust_exact;
        crate::bond::ensure_user_bond(&w, &a).unwrap();
        let start = trust_of();
        mark(&w, first, Outcome::Done, &params).unwrap();
        let after = trust_of();
        assert!(after > start);
        assert_eq!(get(&w, first).unwrap().outcome, Some(Outcome::Done));
        // Done twice, or dropped after done, gives nothing more; dropping gives nothing.
        mark(&w, first, Outcome::Done, &params).unwrap();
        mark(&w, first, Outcome::Dropped, &params).unwrap();
        mark(&w, second, Outcome::Dropped, &params).unwrap();
        assert_eq!(trust_of(), after);
        mark(&w, second, Outcome::Done, &params).unwrap();
        assert_eq!(
            trust_of(),
            after,
            "a dropped plan is not finished later for credit"
        );
    }

    #[test]
    fn pending_promises_count_the_users_undelivered_plans() {
        let w = world();
        let a = p("a");
        let first = plan(&w, Actor::User, Audience::Own(a.clone()), "call", 10);
        plan(&w, Actor::User, Audience::Own(a.clone()), "write", 10);
        plan(&w, Actor::Person(a.clone()), Audience::Own(a), "own", 10);
        assert_eq!(pending_promises(&w).unwrap(), 2);
        mark_delivered(&w, first).unwrap();
        assert_eq!(pending_promises(&w).unwrap(), 1);
    }
}
