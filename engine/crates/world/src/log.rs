//! Connection-private request cache. Only channel summaries are durable.
//! Use explicit temp qualifiers so a connection without a cache cannot
//! accidentally read or write a legacy database's persistent tables.

use rusqlite::{Connection, OptionalExtension, Row};

use crate::fact::{self, Fact};
use crate::types::{ChannelId, PersonId, SegmentId};
use crate::wrapup::{self, Summary};
use crate::{Error, Result};

pub(crate) fn init(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.execute_batch(include_str!("../request_cache.sql"))?;
    Ok(())
}

/// Drop all request bytes, preserving messages, memories and summaries.
pub fn clear(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM temp.log_segment", [])?)
}

/// Discard a provisional segment when a replay fails or is cancelled.
pub fn discard(conn: &Connection, segment: SegmentId) -> Result<()> {
    conn.execute("DELETE FROM temp.log_segment WHERE id = ?1", [segment])?;
    Ok(())
}

pub fn channels(conn: &Connection) -> Result<Vec<ChannelId>> {
    let mut q = conn.prepare_cached(
        "SELECT DISTINCT s.channel FROM temp.log_segment s JOIN channel c ON c.id=s.channel
         WHERE c.deleted_at IS NULL AND s.revision = c.history_revision ORDER BY s.channel",
    )?;
    Ok(q.query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub id: SegmentId,
    pub channel: ChannelId,
    pub seq: u32,
    pub prefix_a: Vec<u8>,
    pub prefix_b: Vec<u8>,
    pub prefix_c: Vec<u8>,
    /// JSON: the request shape that stays byte-identical for the segment's lifetime.
    pub shape: String,
    pub opened_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            _ => Self::User,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub seq: u32,
    pub role: Role,
    pub bytes: Vec<u8>,
    pub at: i64,
}

fn read_segment(row: &Row<'_>) -> rusqlite::Result<Segment> {
    Ok(Segment {
        id: row.get("id")?,
        channel: row.get("channel")?,
        seq: row.get("seq")?,
        prefix_a: row.get("prefix_a")?,
        prefix_b: row.get("prefix_b")?,
        prefix_c: row.get("prefix_c")?,
        shape: row.get("shape")?,
        opened_at: row.get("opened_at")?,
    })
}

/// Read the active segment id without loading participants or prefix bytes.
pub fn current_id(conn: &Connection, channel: ChannelId) -> Result<Option<SegmentId>> {
    let mut stmt = conn.prepare_cached("SELECT (SELECT id FROM temp.log_segment WHERE channel = ?1 AND revision = c.history_revision
                 ORDER BY seq DESC LIMIT 1) FROM channel c WHERE id = ?1")?;
    stmt.query_row([channel], |r| r.get(0))
        .optional()?
        .ok_or_else(|| crate::not_found("channel", channel))
}

/// The segment a channel currently appends to.
pub fn current(conn: &Connection, channel: ChannelId) -> Result<Option<Segment>> {
    let Some(id) = current_id(conn, channel)? else {
        return Ok(None);
    };
    find(conn, id)
}

/// Read a specific segment, even if another segment has since become current.
pub fn get(conn: &Connection, id: SegmentId) -> Result<Segment> {
    find(conn, id)?.ok_or_else(|| crate::not_found("log_segment", id))
}

fn find(conn: &Connection, id: SegmentId) -> Result<Option<Segment>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, channel, seq, prefix_a, prefix_b, prefix_c, shape, opened_at
         FROM temp.log_segment WHERE id = ?1",
    )?;
    Ok(stmt.query_row([id], read_segment).optional()?)
}

/// The request shape alone, for reading the names attached to a segment.
pub fn shape(conn: &Connection, id: SegmentId) -> Result<String> {
    let mut stmt = conn.prepare_cached("SELECT shape FROM temp.log_segment WHERE id = ?1")?;
    stmt.query_row([id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| crate::not_found("log_segment", id))
}

/// The opening time and the last entry's time, or none for an empty log.
/// Entry order follows the sequence, even if the system clock moved backwards.
pub fn span(conn: &Connection, id: SegmentId) -> Result<Option<(i64, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.opened_at, e.at FROM temp.log_entry e JOIN temp.log_segment s ON s.id = e.segment
         WHERE e.segment = ?1 ORDER BY e.seq DESC LIMIT 1",
    )?;
    Ok(stmt
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Open the channel's next segment with its prefix, written once and never rewritten.
/// A rollover passes the previous segment's summary, which must be this channel's; it is
/// kept apart from the segment ([`last_summary`]) so the segment can be dropped.
pub fn open_segment(
    conn: &Connection,
    channel: ChannelId,
    prefix: [&[u8]; 3],
    shape: &str,
    summary: Option<&Summary>,
    now: i64,
) -> Result<SegmentId> {
    crate::atomic(conn, |conn| {
        let revision: i64 = conn
            .query_row(
                "SELECT history_revision FROM channel WHERE id=?1",
                [channel],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| crate::not_found("channel", channel))?;
        if let Some(s) = summary {
            wrapup::check_summary_target(s, channel)?;
        }
        serde_json::from_str::<serde_json::Value>(shape)?;
        let seq: u32 = conn.query_row(
            "SELECT coalesce(max(seq) + 1, 0) FROM temp.log_segment WHERE channel = ?1",
            [channel],
            |r| r.get(0),
        )?;
        // The segment id also namespaces provider cache hints. Starting
        // from 1 on each reopen would reuse another session's hint.
        conn.execute(
            "INSERT INTO temp.log_segment(id, channel, revision, seq, prefix_a, prefix_b, prefix_c, shape, opened_at)
             VALUES (1 + (random() & 0x3fffffffffffffff), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (channel, revision, seq, prefix[0], prefix[1], prefix[2], shape, now),
        )?;
        let id = SegmentId(conn.last_insert_rowid());
        if let Some(s) = summary.filter(|s| !s.text.trim().is_empty())
            && last_summary(conn, channel)?.is_none_or(|known| known.text != s.text)
        {
            conn.execute(
                "INSERT INTO channel_summary(channel, at, text) VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel, at) DO UPDATE SET text=excluded.text, usable=1",
                (channel, now, &s.text),
            )?;
        }
        // Retain two previous segments for recent rewinds and retries. Older rewinds
        // reconstruct from history, just like reopening the file.
        if seq >= 3 {
            conn.execute(
                "DELETE FROM temp.log_segment WHERE channel = ?1 AND seq < ?2",
                (channel, seq - 2),
            )?;
        }
        Ok(id)
    })
}

/// The newest summary a rollover of `channel` wrote, for a segment opened without a
/// wrap-up (the log was dropped or never existed).
pub fn last_summary(conn: &Connection, channel: ChannelId) -> Result<Option<Summary>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT text FROM channel_summary WHERE channel = ?1 AND usable = 1 ORDER BY at DESC LIMIT 1",
            [channel],
            |r| r.get(0),
        )
        .optional()?;
    Ok(text.map(|text| Summary {
        channel,
        audience: fact::channel_audience(channel),
        text,
    }))
}

/// Append one entry after the prefix; returns its sequence number.
pub fn append(
    conn: &Connection,
    segment: SegmentId,
    role: Role,
    bytes: &[u8],
    at: i64,
) -> Result<u32> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO temp.log_entry(segment, seq, role, bytes, at)
         SELECT ?1, coalesce(max(seq) + 1, 0), ?2, ?3, ?4
         FROM temp.log_entry WHERE segment = ?1
         RETURNING seq",
    )?;
    stmt.query_one((segment, role.as_str(), bytes, at), |r| r.get(0))
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(err, _)
                if err.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY =>
            {
                Error::Invalid(format!("segment {segment} does not exist"))
            }
            e => e.into(),
        })
}

pub fn entries(conn: &Connection, segment: SegmentId) -> Result<Vec<Entry>> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, role, bytes, at FROM temp.log_entry WHERE segment = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map([segment], |r| {
        Ok(Entry {
            seq: r.get(0)?,
            role: Role::parse(&r.get::<_, String>(1)?),
            bytes: r.get(2)?,
            at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Cut a segment's tail: the entries from `from_seq` on go. The bytes before the cut are
/// untouched, so the prefix a provider cached stays valid.
pub fn truncate(conn: &Connection, segment: SegmentId, from_seq: u32) -> Result<()> {
    conn.execute(
        "DELETE FROM temp.log_entry WHERE segment = ?1 AND seq >= ?2",
        (segment, from_seq),
    )?;
    Ok(())
}

/// Invalidate every rendered copy of a conversation, including the
/// previous segments a rewind might otherwise reactivate.
pub(crate) fn forget(conn: &Connection, channel: ChannelId) -> Result<()> {
    conn.execute("DELETE FROM temp.log_segment WHERE channel = ?1", [channel])?;
    Ok(())
}

/// The memories a segment's opening block may carry for `speaker`: in a channel only
/// he and the user read, everything he may recall; in one others read, only what every
/// person there may recall ([`fact::shared_visible`]). The host has none.
pub fn opening_memories(
    conn: &Connection,
    channel: ChannelId,
    speaker: Option<&PersonId>,
) -> Result<Vec<Fact>> {
    fact::visible_to(conn, speaker, channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel;
    use crate::fact::Audience;
    use crate::testing::*;

    #[test]
    fn segments_number_per_channel_and_entries_append() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        assert_eq!(current(&w, c).unwrap(), None);
        assert_eq!(current_id(&w, c).unwrap(), None);
        assert!(matches!(
            current_id(&w, ChannelId(99)),
            Err(Error::NotFound { .. })
        ));
        let s0 = open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, 1).unwrap();
        assert_eq!(current_id(&w, c).unwrap(), Some(s0));
        assert_eq!(shape(&w, s0).unwrap(), "{}");
        assert_eq!(span(&w, s0).unwrap(), None);
        assert_eq!(append(&w, s0, Role::User, b"hi", 5).unwrap(), 0);
        assert_eq!(span(&w, s0).unwrap(), Some((1, 5)));
        assert_eq!(append(&w, s0, Role::Assistant, b"yo", 3).unwrap(), 1);
        assert_eq!(span(&w, s0).unwrap(), Some((1, 3)));
        assert_eq!(entries(&w, s0).unwrap()[1].role, Role::Assistant);
        let summary = Summary {
            channel: c,
            audience: Audience::Participants(c),
            text: "s".into(),
        };
        let s1 = open_segment(&w, c, [b"A", b"B", b"C2"], "{}", Some(&summary), 4).unwrap();
        let cur = current(&w, c).unwrap().unwrap();
        assert_eq!((cur.id, cur.seq), (s1, 1));
        assert_eq!(get(&w, s1).unwrap(), cur);
        assert_eq!(get(&w, s0).unwrap().prefix_c, b"C");
        assert!(matches!(
            get(&w, SegmentId(99)),
            Err(Error::NotFound { .. })
        ));
        assert!(open_segment(&w, c, [b"A", b"B", b"C"], "not json", None, 5).is_err());
        assert!(append(&w, SegmentId(99), Role::User, b"x", 6).is_err());
    }

    #[test]
    fn clearing_the_cache_preserves_the_summary() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let summary = Summary {
            channel: c,
            audience: Audience::Participants(c),
            text: "earlier".into(),
        };
        open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, 1).unwrap();
        let s1 = open_segment(&w, c, [b"A", b"B", b"C"], "{}", Some(&summary), 2).unwrap();
        append(&w, s1, Role::User, b"hi", 3).unwrap();
        assert_eq!(clear(&w).unwrap(), 2);
        assert_eq!(current(&w, c).unwrap(), None);
        let left: i64 = w
            .query_row("SELECT count(*) FROM temp.log_entry", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
        // Nothing of the conversation's summary is lost with its log.
        assert_eq!(last_summary(&w, c).unwrap().unwrap().text, "earlier");
        // A second sweep finds nothing, and the channel can open a segment again.
        assert_eq!(clear(&w).unwrap(), 0);
        let again = open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, 6).unwrap();
        assert_eq!(current(&w, c).unwrap().unwrap().id, again);
    }

    #[test]
    fn only_external_history_edits_invalidate_a_live_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.sqlite");
        let local = crate::World::open(&path).unwrap();
        let other = crate::World::open_existing(&path, None).unwrap();
        let ch = channel::direct(&local, &p("ann")).unwrap();
        let seg = open_segment(&local, ch, [b"a", b"b", b"c"], "{}", None, 0).unwrap();
        let post = |db: &Connection| {
            crate::message::append(db, ch, &crate::Actor::User, "hello", None, None, 1).unwrap()
        };
        let first = post(&local);
        channel::mark_read(&other, ch, first).unwrap();
        assert_eq!(current_id(&local, ch).unwrap(), Some(seg));
        crate::message::remove(&other, first).unwrap();
        assert_eq!(post(&local), first, "SQLite reused the rowid");
        assert!(current_id(&local, ch).unwrap().is_none());
        for i in 1..=6 {
            open_segment(&local, ch, [b"a", b"b", b"c"], "{}", None, i).unwrap();
        }
        assert_eq!(
            local
                .query_row("SELECT count(*) FROM temp.log_segment", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            3
        );
    }

    #[test]
    fn a_summary_cannot_open_another_channel() {
        let w = world();
        let a = channel::direct(&w, &p("a")).unwrap();
        let b = channel::direct(&w, &p("b")).unwrap();
        let summary = Summary {
            channel: a,
            audience: Audience::Participants(a),
            text: "private".into(),
        };
        assert!(open_segment(&w, b, [b"A", b"B", b"C"], "{}", Some(&summary), 1).is_err());
        assert_eq!(current(&w, b).unwrap(), None);
    }
}
