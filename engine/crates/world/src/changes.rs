//! Poll changes committed by other connections to one save. Versions are
//! connection-local. Cursors contain row ids and never move between saves.

use std::collections::{BTreeMap, BTreeSet};

use crate::{ChannelId, Connection, FactId, MessageId, Result, message, scene};

/// Only commits from another connection change this number.
pub fn version(conn: &Connection) -> Result<i64> {
    let mut statement = conn.prepare_cached("PRAGMA data_version")?;
    Ok(statement.query_row([], |row| row.get(0))?)
}

// Reconcile recently issued rowids without scanning an entire save. Older
// edits and deletions still invalidate the channel, even outside this window.
const RECENT: i64 = 128;

type Anchors = BTreeMap<MessageId, (ChannelId, String)>;

#[derive(Debug, Clone, Default)]
pub struct Cursor {
    message: i64,
    fact: i64,
    revisions: BTreeMap<ChannelId, i64>,
    recent: Anchors,
}

impl Cursor {
    pub fn last_message(&self) -> i64 {
        self.message
    }

    /// Establish the boundary in one snapshot. No picture data is loaded.
    pub fn current(conn: &Connection) -> Result<Self> {
        crate::snapshot(conn, |conn| {
            let (message, fact) = marks(conn)?;
            Ok(Self {
                message,
                fact,
                revisions: revisions(conn)?,
                recent: anchors(conn, message)?,
            })
        })
    }

    /// Collect one consistent page. After a rewind, follow the lower ids again.
    /// New facts follow the last message page, including an exactly full page.
    pub fn read(&self, conn: &Connection, limit: u32) -> Result<Page> {
        if limit == 0 {
            return Err(crate::Error::Invalid("page limit must be positive".into()));
        }
        crate::snapshot(conn, |conn| {
            let (max_message, max_fact) = marks(conn)?;
            let current = revisions(conn)?;
            let mut refresh: BTreeSet<_> = current
                .keys()
                .chain(self.revisions.keys())
                .filter(|ch| self.revisions.get(ch) != current.get(ch))
                .copied()
                .collect();
            let mut next = self.clone();
            let mut messages = Vec::new();
            let mut more = false;
            next.message = self.message.min(max_message);
            next.fact = self.fact.min(max_fact);

            // A delete and reinsert can leave max(id) unchanged. Recheck the
            // previously delivered tail before advancing, and never re-emit
            // unaffected siblings. The next poll resumes even on a full page.
            if !refresh.is_empty() && self.message > 0 {
                let mut retained = BTreeMap::new();
                for (id, stamp) in anchors(conn, next.message)? {
                    let old = self.recent.get(&id);
                    if id.0 > self.message.saturating_sub(RECENT) && old != Some(&stamp) {
                        if messages.len() == limit as usize {
                            more = true;
                            if let Some(old) = old {
                                retained.insert(id, old.clone());
                            }
                            continue;
                        }
                        let row = message::get(conn, id)?;
                        if !row.is_draft() {
                            messages.push(row);
                        }
                    }
                    retained.insert(id, stamp);
                }
                next.recent = retained;
            }
            if !more {
                next.revisions = current;
                let remaining = limit - messages.len() as u32;
                if next.message < max_message && remaining > 0 {
                    let mut appended = BTreeMap::<ChannelId, i64>::new();
                    for row in message::all_since(conn, next.message, remaining)? {
                        *appended.entry(row.channel).or_default() += 1;
                        next.message = row.id.0;
                        next.recent
                            .insert(row.id, (row.channel, scene::fingerprint(&row)));
                        if !row.is_draft() {
                            messages.push(row);
                        }
                    }
                    // A pure append already carries its channel, or is a draft
                    // that is not yet ready for a history refresh.
                    refresh.retain(|ch| {
                        let before = self.revisions.get(ch).copied().unwrap_or(0);
                        next.revisions.get(ch).copied()
                            != Some(before.saturating_add(appended.get(ch).copied().unwrap_or(0)))
                    });
                    let floor = next.message.saturating_sub(RECENT);
                    next.recent.retain(|id, _| id.0 > floor);
                }
                more = next.message < max_message;
            }
            let mut facts = Vec::new();
            if !more && next.fact < max_fact {
                let mut statement =
                    conn.prepare_cached("SELECT id FROM fact WHERE id > ?1 ORDER BY id")?;
                let rows = statement.query_map([next.fact], |row| row.get(0))?;
                facts = rows.collect::<rusqlite::Result<_>>()?;
                next.fact = max_fact;
            }
            Ok(Page {
                messages,
                refresh,
                facts,
                next,
                more,
            })
        })
    }
}

/// The same identity as local announcements. Bound the interval by id to
/// distinguish a new insertion in a gap from an older pre-existing row.
/// Do not decode attachments or tool metadata for unchanged messages.
fn anchors(conn: &Connection, end: i64) -> Result<Anchors> {
    let mut statement = conn.prepare_cached(
        "SELECT id, channel, author, at, text FROM message WHERE id > ?1 AND id <= ?2",
    )?;
    let rows = statement.query_map((end.saturating_sub(RECENT), end), |row| {
        let stamp = scene::fingerprint_parts(
            &row.get::<_, String>(2)?,
            row.get(3)?,
            &row.get::<_, String>(4)?,
        );
        Ok((row.get(0)?, (row.get(1)?, stamp)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn marks(conn: &Connection) -> Result<(i64, i64)> {
    let mut statement = conn.prepare_cached(
        "SELECT coalesce((SELECT max(id) FROM message), 0),
                coalesce((SELECT max(id) FROM fact), 0)",
    )?;
    Ok(statement.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?)
}

fn revisions(conn: &Connection) -> Result<BTreeMap<ChannelId, i64>> {
    let mut statement = conn
        .prepare_cached("SELECT id, history_revision FROM channel WHERE history_revision <> 0")?;
    Ok(statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug)]
pub struct Page {
    /// Channels requiring a history reload even when no new row is visible.
    pub refresh: BTreeSet<ChannelId>,
    pub messages: Vec<message::Message>,
    pub facts: Vec<FactId>,
    pub next: Cursor,
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Actor, FactKind, channel, fact,
        testing::{p, world},
    };

    #[test]
    fn nested_reads_stay_on_the_same_snapshot_while_another_client_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.sqlite");
        let reader = crate::World::open(&path).unwrap();
        reader.pragma_update(None, "journal_mode", "WAL").unwrap();
        let ch = channel::direct(&reader, &p("amy")).unwrap();
        let writer = Connection::open(&path).unwrap();
        let start = crate::snapshot(&reader, |conn| {
            let start = Cursor::current(conn)?;
            message::append(&writer, ch, &Actor::User, "hello", None, None, 1)?;
            assert!(start.read(conn, 1)?.messages.is_empty());
            Ok(start)
        })
        .unwrap();
        assert!(reader.is_autocommit());
        assert_eq!(start.read(&reader, 1).unwrap().messages[0].text, "hello");
    }

    #[test]
    fn replacements_and_completions_share_the_page_budget_with_appends() {
        let w = world();
        let ch = channel::direct(&w, &p("amy")).unwrap();
        let send = |text| message::append(&w, ch, &Actor::User, text, None, None, 1).unwrap();
        let old = send("one");
        let draft = message::Draft::start(&w, ch, &Actor::Person(p("amy")), 2).unwrap();
        let last = send("old");
        let cursor = Cursor::current(&w).unwrap();
        draft.complete(&w, "completed", None, None, None).unwrap();
        message::remove(&w, last).unwrap();
        assert_eq!(send("replacement"), last);
        let newest = send("added");
        let a = cursor.read(&w, 1).unwrap();
        assert!(a.more);
        assert_eq!(a.messages[0].id, draft.id());
        let b = a.next.read(&w, 1).unwrap();
        assert!(b.more);
        assert_eq!(b.messages[0].text, "replacement");
        let c = b.next.read(&w, 1).unwrap();
        assert!(!c.more);
        assert_eq!(c.messages[0].id, newest);
        assert!(c.next.read(&w, 1).unwrap().messages.is_empty());
        for _ in 0..RECENT {
            send("overflow");
        }
        let start = Cursor::current(&w).unwrap();
        message::set_tool_calls(&w, old, &serde_json::json!([{"future": true}])).unwrap();
        let metadata = start.read(&w, 1).unwrap();
        assert!(metadata.messages.is_empty());
        assert!(metadata.refresh.contains(&ch));
        let start = metadata.next;
        message::remove(&w, old).unwrap();
        assert!(message::set_tool_calls(&w, old, &serde_json::json!([])).is_err());
        assert!(message::set_attachment(&w, old, &serde_json::json!({})).is_err());
        let page = start.read(&w, 1).unwrap();
        assert!(page.messages.is_empty());
        assert!(page.refresh.contains(&ch));
    }

    #[test]
    fn messages_and_facts_are_read_once_even_when_the_last_page_is_full() {
        let w = world();
        let ch = channel::direct(&w, &p("amy")).unwrap();
        let start = Cursor::current(&w).unwrap();
        let version_before = version(&w).unwrap();
        let send = |text| message::append(&w, ch, &Actor::User, text, None, None, 1).unwrap();
        let one = send("one");
        let two = send("two");
        let fact = fact::write(
            &w,
            &fact::NewFact::new(Actor::User, fact::Audience::World, FactKind::Fact, "tea"),
            1,
        )
        .unwrap()
        .id();
        assert_eq!(version(&w).unwrap(), version_before);
        let first = start.read(&w, 1).unwrap();
        assert_eq!(first.messages[0].id, one);
        assert!(first.more && first.facts.is_empty());
        let second = first.next.read(&w, 1).unwrap();
        assert_eq!(second.messages[0].id, two);
        assert_eq!(second.facts, [fact]);
        assert!(!second.more);
        message::remove(&w, two).unwrap();
        let back = second.next.read(&w, 1).unwrap();
        assert_eq!(back.next.message, one.0);
        assert!(back.messages.is_empty() && back.facts.is_empty());
        let reused = send("again");
        assert_eq!(reused, two);
        assert_eq!(back.next.read(&w, 1).unwrap().messages[0].text, "again");
    }
}
