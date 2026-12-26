//! The append-only session log: storage only. What goes into the bytes is the agent's;
//! this module guarantees that sent bytes are never rewritten and that a segment's
//! opening block is built only from material its readers may see.

use rusqlite::{Connection, OptionalExtension, Row};

use crate::fact::{self, Fact};
use crate::types::{ChannelId, PersonId, SegmentId};
use crate::wrapup::{self, Summary};
use crate::{Error, Result, channel};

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
    /// The build/prompt digest the segment was written under; `""` for a segment of a save
    /// from before it was recorded.
    pub digest: String,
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
        digest: row.get("digest")?,
    })
}

/// Read the active segment id without loading participants or prefix bytes.
pub fn current_id(conn: &Connection, channel: ChannelId) -> Result<Option<SegmentId>> {
    let mut stmt = conn.prepare_cached("SELECT log_segment FROM channel WHERE id = ?1")?;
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
        "SELECT id, channel, seq, prefix_a, prefix_b, prefix_c, shape, opened_at, digest
         FROM log_segment WHERE id = ?1",
    )?;
    Ok(stmt.query_row([id], read_segment).optional()?)
}

/// The request shape alone, for reading the names attached to a segment.
pub fn shape(conn: &Connection, id: SegmentId) -> Result<String> {
    let mut stmt = conn.prepare_cached("SELECT shape FROM log_segment WHERE id = ?1")?;
    stmt.query_row([id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| crate::not_found("log_segment", id))
}

/// The opening time and the last entry's time, or none for an empty log.
/// Entry order follows the sequence, even if the system clock moved backwards.
pub fn span(conn: &Connection, id: SegmentId) -> Result<Option<(i64, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.opened_at, e.at FROM log_entry e JOIN log_segment s ON s.id = e.segment
         WHERE e.segment = ?1 ORDER BY e.seq DESC LIMIT 1",
    )?;
    Ok(stmt
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Open the channel's next segment with its prefix, written once and never rewritten.
/// A rollover passes the previous segment's summary, which must be this channel's; it is
/// kept apart from the segment ([`last_summary`]) so the segment can be dropped. `digest`
/// is the build/prompt digest the prefix was made under ([`discard_stale`]).
pub fn open_segment(
    conn: &Connection,
    channel: ChannelId,
    prefix: [&[u8]; 3],
    shape: &str,
    summary: Option<&Summary>,
    digest: &str,
    now: i64,
) -> Result<SegmentId> {
    crate::atomic(conn, |conn| {
        if let Some(s) = summary {
            wrapup::check_summary_target(s, channel)?;
        }
        serde_json::from_str::<serde_json::Value>(shape)?;
        let seq: u32 = conn.query_row(
            "SELECT coalesce(max(seq) + 1, 0) FROM log_segment WHERE channel = ?1",
            [channel],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO log_segment(channel, seq, prefix_a, prefix_b, prefix_c, shape, opened_at, digest)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (channel, seq, prefix[0], prefix[1], prefix[2], shape, now, digest),
        )?;
        let id = SegmentId(conn.last_insert_rowid());
        // A summary carried over unchanged (a segment reopened after a drop) is not stored twice.
        let known = last_summary(conn, channel)?.map(|s| s.text);
        if let Some(s) = summary
            .filter(|s| !s.text.trim().is_empty())
            .filter(|s| known.as_deref() != Some(s.text.as_str()))
        {
            conn.execute(
                "INSERT OR REPLACE INTO channel_summary(channel, at, text) VALUES (?1, ?2, ?3)",
                (channel, now, &s.text),
            )?;
        }
        channel::set_log_segment(conn, channel, id)?;
        Ok(id)
    })
}

/// The newest summary a rollover of `channel` wrote, for a segment opened without a
/// wrap-up (the log was dropped or never existed).
pub fn last_summary(conn: &Connection, channel: ChannelId) -> Result<Option<Summary>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT text FROM channel_summary WHERE channel = ?1 ORDER BY at DESC LIMIT 1",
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

/// Drop every segment (with its entries) not written under `digest`: the log is a cache
/// of what was sent, and a build that would have sent other bytes cannot extend it. The
/// channels' next turn opens a fresh segment from messages, summary and memories. Returns
/// how many segments went.
pub fn discard_stale(conn: &Connection, digest: &str) -> Result<usize> {
    crate::atomic(conn, |conn| {
        conn.execute(
            "UPDATE channel SET log_segment = NULL
             WHERE log_segment IN (SELECT id FROM log_segment WHERE digest <> ?1)",
            [digest],
        )?;
        Ok(conn.execute("DELETE FROM log_segment WHERE digest <> ?1", [digest])?)
    })
}

/// Append one entry after the prefix; returns its sequence number.
pub fn append(
    conn: &Connection,
    segment: SegmentId,
    role: Role,
    bytes: &[u8],
    at: i64,
) -> Result<u32> {
    // Allocate the number inside the insert so two connections cannot choose
    // the same slot between a separate SELECT and INSERT.
    let mut stmt = conn.prepare_cached(
        "INSERT INTO log_entry(segment, seq, role, bytes, at)
         SELECT ?1, coalesce(max(seq) + 1, 0), ?2, ?3, ?4
         FROM log_entry WHERE segment = ?1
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
        "SELECT seq, role, bytes, at FROM log_entry WHERE segment = ?1 ORDER BY seq",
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
        "DELETE FROM log_entry WHERE segment = ?1 AND seq >= ?2",
        (segment, from_seq),
    )?;
    Ok(())
}

/// Rewrite one entry (`Some`) or drop it (`None`). Used when the user deletes a message:
/// what the model is shown must not keep it. Everything after the entry loses its cached
/// prefix at the next request, which is the price of the deletion.
pub fn replace_entry(
    conn: &Connection,
    segment: SegmentId,
    seq: u32,
    bytes: Option<&[u8]>,
) -> Result<()> {
    match bytes {
        Some(b) => conn.execute(
            "UPDATE log_entry SET bytes = ?3 WHERE segment = ?1 AND seq = ?2",
            (segment, seq, b),
        )?,
        None => conn.execute(
            "DELETE FROM log_entry WHERE segment = ?1 AND seq = ?2",
            (segment, seq),
        )?,
    };
    Ok(())
}

/// Rewrite a segment's opening block C, which carries the last messages of the segment
/// before it. Only for taking a deleted message out of it.
pub fn replace_prefix_c(conn: &Connection, segment: SegmentId, bytes: &[u8]) -> Result<()> {
    conn.execute(
        "UPDATE log_segment SET prefix_c = ?2 WHERE id = ?1",
        (segment, bytes),
    )?;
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
        let s0 = open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, "d", 1).unwrap();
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
        let s1 = open_segment(&w, c, [b"A", b"B", b"C2"], "{}", Some(&summary), "d", 4).unwrap();
        let cur = current(&w, c).unwrap().unwrap();
        assert_eq!((cur.id, cur.seq), (s1, 1));
        assert_eq!(get(&w, s1).unwrap(), cur);
        assert_eq!(get(&w, s0).unwrap().prefix_c, b"C");
        assert!(matches!(
            get(&w, SegmentId(99)),
            Err(Error::NotFound { .. })
        ));
        assert!(open_segment(&w, c, [b"A", b"B", b"C"], "not json", None, "d", 5).is_err());
        assert!(append(&w, SegmentId(99), Role::User, b"x", 6).is_err());
    }

    #[test]
    fn a_stale_segment_is_dropped_and_the_summary_outlives_it() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let other = channel::direct(&w, &p("b")).unwrap();
        let summary = Summary {
            channel: c,
            audience: Audience::Participants(c),
            text: "earlier".into(),
        };
        open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, "old", 1).unwrap();
        let s1 = open_segment(&w, c, [b"A", b"B", b"C"], "{}", Some(&summary), "old", 2).unwrap();
        append(&w, s1, Role::User, b"hi", 3).unwrap();
        let kept = open_segment(&w, other, [b"A", b"B", b"C"], "{}", None, "new", 4).unwrap();
        append(&w, kept, Role::User, b"yo", 5).unwrap();

        assert_eq!(discard_stale(&w, "new").unwrap(), 2);
        assert_eq!(current(&w, c).unwrap(), None);
        assert_eq!(current(&w, other).unwrap().unwrap().id, kept);
        assert_eq!(entries(&w, kept).unwrap().len(), 1);
        let left: i64 = w
            .query_row("SELECT count(*) FROM log_entry", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
        // Nothing of the conversation's summary is lost with its log.
        assert_eq!(last_summary(&w, c).unwrap().unwrap().text, "earlier");
        assert_eq!(last_summary(&w, other).unwrap(), None);
        // A second sweep finds nothing, and the channel can open a segment again.
        assert_eq!(discard_stale(&w, "new").unwrap(), 0);
        let again = open_segment(&w, c, [b"A", b"B", b"C"], "{}", None, "new", 6).unwrap();
        assert_eq!(current(&w, c).unwrap().unwrap().id, again);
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
        assert!(open_segment(&w, b, [b"A", b"B", b"C"], "{}", Some(&summary), "d", 1).is_err());
        assert_eq!(current(&w, b).unwrap(), None);
    }
}
