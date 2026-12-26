//! Poll changes committed by other connections to one save. Versions are
//! connection-local. Cursors contain row ids and never move between saves.

use crate::{Connection, FactId, Result, message};

/// Only commits from another connection change this number.
pub fn version(conn: &Connection) -> Result<i64> {
    let mut statement = conn.prepare_cached("PRAGMA data_version")?;
    Ok(statement.query_row([], |row| row.get(0))?)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Cursor {
    pub message: i64,
    pub fact: i64,
}

impl Cursor {
    /// Read both high-water marks from one snapshot, without loading any payload.
    pub fn current(conn: &Connection) -> Result<Self> {
        let mut statement = conn.prepare_cached(
            "SELECT coalesce((SELECT max(id) FROM message), 0),
                    coalesce((SELECT max(id) FROM fact), 0)",
        )?;
        Ok(statement.query_row([], |row| {
            Ok(Self {
                message: row.get(0)?,
                fact: row.get(1)?,
            })
        })?)
    }

    /// Collect one consistent page. After a rewind, follow the lower ids again.
    /// New facts follow the last message page, including an exactly full page.
    pub fn read(self, conn: &Connection, limit: u32) -> Result<Page> {
        if limit == 0 {
            return Err(crate::Error::Invalid("page limit must be positive".into()));
        }
        crate::snapshot(conn, |conn| {
            let newest = Self::current(conn)?;
            let messages = if newest.message > self.message {
                message::all_since(conn, self.message, limit)?
            } else {
                Vec::new()
            };
            let mut next = Self {
                message: messages
                    .last()
                    .map_or(self.message.min(newest.message), |m| m.id.0),
                fact: self.fact.min(newest.fact),
            };
            let more = next.message < newest.message;
            let mut facts = Vec::new();
            if !more && next.fact < newest.fact {
                let mut statement =
                    conn.prepare_cached("SELECT id FROM fact WHERE id > ?1 ORDER BY id")?;
                let rows = statement.query_map([next.fact], |row| row.get(0))?;
                facts = rows.collect::<rusqlite::Result<_>>()?;
                next.fact = newest.fact;
            }
            Ok(Page {
                messages,
                facts,
                next,
                more,
            })
        })
    }
}

#[derive(Debug)]
pub struct Page {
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
