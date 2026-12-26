//! What the last step (schema 9 to 10) does to memories, counted before it runs so the
//! report can say it. The conversion rules themselves are in `steps/0010.sql`; the
//! queries here describe the same rows with the schema 9 columns.

use rusqlite::Connection;

/// Rows by what they become.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Memory {
    /// Commitments with a due time, now plans (owner both).
    pub plans: i64,
    /// Of those plans, the ones that had been brought up (outcome kept), now raised.
    pub plans_raised: i64,
    /// Commitments with no due time, now events: nothing could ever raise them.
    pub events_from_commitments: i64,
    /// Facts about the user, or written by the user or the host about nobody: kept as facts.
    pub facts_kept: i64,
    /// Any other fact, now an event.
    pub events_from_facts: i64,
    /// Hurts, unchanged.
    pub hurts: i64,
    /// World facts that told of a daily event.
    pub event_facts: i64,
    /// Daily events.
    pub daily_events: i64,
    /// Openings of the dropped kind event.
    pub event_seeds: i64,
}

/// The world facts that told of a daily event: world audience, with an end or still pointed
/// at by the event table.
const EVENT_FACT: &str = "audience_kind = 'world'
    AND (expires IS NOT NULL OR id IN (SELECT fact FROM daily_event WHERE fact IS NOT NULL))";

fn count(conn: &Connection, sql: &str) -> rusqlite::Result<i64> {
    conn.query_row(sql, [], |r| r.get(0))
}

/// Count a schema 9 save. Call it after the layout is at 9 and before the last step.
pub fn survey(conn: &Connection) -> rusqlite::Result<Memory> {
    let live = format!("NOT ({EVENT_FACT})");
    let kept_fact = "kind = 'fact' AND (coalesce(about_kind, '') = 'user'
        OR (about_kind IS NULL AND author IN ('user', 'host')))";
    Ok(Memory {
        plans: count(
            conn,
            &format!(
                "SELECT count(*) FROM fact WHERE kind = 'commitment' AND due IS NOT NULL AND {live}"
            ),
        )?,
        plans_raised: count(
            conn,
            &format!(
                "SELECT count(*) FROM fact WHERE kind = 'commitment' AND due IS NOT NULL AND {live}
                   AND (outcome = 'kept' OR (outcome IS NULL AND delivered = 1))"
            ),
        )?,
        events_from_commitments: count(
            conn,
            &format!(
                "SELECT count(*) FROM fact WHERE kind = 'commitment' AND due IS NULL AND {live}"
            ),
        )?,
        facts_kept: count(
            conn,
            &format!("SELECT count(*) FROM fact WHERE {kept_fact} AND {live}"),
        )?,
        events_from_facts: count(
            conn,
            &format!(
                "SELECT count(*) FROM fact WHERE kind = 'fact' AND NOT ({kept_fact}) AND {live}"
            ),
        )?,
        hurts: count(conn, "SELECT count(*) FROM fact WHERE kind = 'hurt'")?,
        event_facts: count(
            conn,
            &format!("SELECT count(*) FROM fact WHERE {EVENT_FACT}"),
        )?,
        daily_events: count(conn, "SELECT count(*) FROM daily_event")?,
        event_seeds: count(conn, "SELECT count(*) FROM seed WHERE kind = 'event'")?,
    })
}
