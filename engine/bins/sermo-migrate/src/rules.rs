//! This release's rules for what a save holds, applied after the layout is current.
//!
//! A save holds the chat records and what was generated from them. Prompts and the
//! context built from the pack change with every build, so none of it is kept: the app
//! rebuilds it from code and pack. The table below is the whole policy; the tool prints
//! it in `--help` and a test checks that it names every table of the current layout.

use rusqlite::Connection;

/// The keep / convert / drop table, per kind of content, the same for every source format.
pub const POLICY: &str = "\
Kept as they are:
  message          the chat records (text, quotes, tool calls, attachments)
  channel, channel_participant
                   conversations and who is in them
  channel_summary  the summaries a conversation roll-over wrote
  seed, session    the reasons people spoke first, open sessions
  bond             relationships and trust
  settings         user preferences and optional extensions, including unknown keys
  save_meta        unrecognised metadata is kept without interpreting it
  picture, user_avatar
                   pictures
  meter            the usage meter
Converted:
  every table of an older layout gets the columns later releases added, with defaults
  (schema steps 1 to 11); the request model of 1.0.0 to 1.0.3 is rebuilt into the
  layout of 1.1.1 first: conclusion memories become plain memories, call shape ask becomes
  direct
  message, channel_summary
                   keep the transcript, but exclude earlier context in channels that
                   could have seen a withdrawn memory
  fact             memories are sorted into the four classes of schema 10:
                   a commitment with a due time becomes a plan (owner both; outcome kept
                   becomes raised, lapsed stays lapsed, a brought-up one with no outcome
                   becomes raised); a commitment with no due time becomes an event, since
                   nothing could raise it; a fact about the user, or written by the user or
                   the host about nobody, stays a fact; any other fact becomes an event;
                   a hurt stays a hurt. about becomes subject: the user, 'person:<id>' or
                   none (a pointer to a fact or a citation is none)
  seed, session    kind and cause commitment become plan
  save_meta        rewritten: app version of this tool, pack name and version with --folio
Dropped:
  daily_event      the daily events (the feature is gone), with the world facts that told
                   of them and the openings of kind event
  settings keys    events.per_day, events.tried, legacy prompt.* material
  log_segment, log_entry
                   the stored model log: prompt blocks, request shape, sent and received
                   bytes. Only the open connection caches requests in memory
  channel.log_segment
                   the pointer into that log
  task             the removed request model (1.0.0 to 1.0.3), with the openings
                   (conclusion, pinned) and sessions (ask) that belonged to it
";

/// What the rules took out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub log_segments: i64,
    pub log_entries: i64,
    pub settings: Vec<String>,
}

/// Only explicitly retired data may be discarded. A new setting, a plugin
/// namespace or an extra metadata field needs no entry in an allowlist.
pub fn apply(conn: &Connection) -> rusqlite::Result<Dropped> {
    let mut stmt = conn.prepare(
        "DELETE FROM settings WHERE key IN ('events.per_day', 'events.tried')
            OR key GLOB 'prompt.*' RETURNING key",
    )?;
    let mut settings = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    settings.sort();
    Ok(Dropped {
        settings,
        ..Dropped::default()
    })
}

pub fn tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?
    .query_map([], |r| r.get(0))?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_names_every_table_of_the_current_layout() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(world::SCHEMA).unwrap();
        for table in tables(&c).unwrap() {
            assert!(POLICY.contains(&table), "{table} is not in the policy text");
        }
        // What the last step takes out is named under Dropped.
        let dropped = &POLICY[POLICY.find("Dropped:").unwrap()..];
        for gone in ["daily_event", "events.per_day", "events.tried"] {
            assert!(dropped.contains(gone), "{gone}");
        }
    }
}
