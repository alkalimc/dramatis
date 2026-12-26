//! Reversible removal of a reply being regenerated.

use super::{
    Actor, COLUMNS, Connection, Error, Message, MessageId, OptionalExtension, Result, Value, get,
    remove_row,
};

type Columns = Vec<(String, rusqlite::types::Value)>;

/// Preserve additive columns, including binary values. Generated columns are
/// computed by SQLite at restore time. Table and key names are internal constants.
fn capture(
    conn: &Connection,
    table: &str,
    key: &str,
    id: &dyn rusqlite::ToSql,
    known: &str,
) -> Result<Option<Columns>> {
    let columns = conn
        .prepare_cached("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden=0")?
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let names: Vec<_> = columns
        .into_iter()
        .filter(|c| !known.split(", ").any(|name| name == c))
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!("SELECT {} FROM {table} WHERE {key}=?1", names.join(",")),
            [id],
            |r| {
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| Ok((name, r.get(i)?)))
                    .collect::<rusqlite::Result<_>>()
            },
        )
        .optional()?)
}

/// A reply removed for replacement. Only a previously stored row can be restored
/// without applying the rules for sending a new message.
#[must_use]
pub struct WithdrawnReply {
    original: Message,
    scenes: Vec<(String, String)>,
    extra: Columns,
    picture: Option<Columns>,
    was_read: bool,
    context_epoch: i64,
}

impl WithdrawnReply {
    pub fn take(conn: &Connection, id: MessageId) -> Result<Self> {
        crate::atomic(conn, |conn| {
            let original = get(conn, id)?;
            if original.author == Actor::User {
                return Err(Error::Invalid("cannot regenerate a user message".into()));
            }
            let (was_read, context_epoch) = conn.query_row(
                "SELECT coalesce(read_up_to >= ?2, 0), context_epoch FROM channel WHERE id = ?1",
                (original.channel, id),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let extra = capture(conn, "message", "id", &id, COLUMNS)?.unwrap_or_default();
            // The last reference may disappear during regeneration. Keep the
            // bytes next to the withdrawn row so a rollback restores both.
            let picture = match original
                .attachment
                .as_ref()
                .and_then(|a| a.get("picture"))
                .and_then(Value::as_str)
            {
                Some(hash) => capture(conn, "picture", "hash", &hash, "")?,
                None => None,
            };
            let scenes = crate::scene::take(conn, &original)?;
            remove_row(conn, &original)?;
            Ok(Self {
                original,
                picture,
                was_read,
                context_epoch,
                scenes,
                extra,
            })
        })
    }

    pub fn original(&self) -> &Message {
        &self.original
    }

    /// Restore history even if the speaker was disabled or the group changed
    /// during the request. Preserve a newer archive choice and never overwrite
    /// a row another connection has inserted using the same id.
    pub fn restore(self, conn: &Connection) -> Result<Message> {
        let m = self.original;
        crate::atomic(conn, |conn| {
            if let Some(picture) = self.picture {
                let columns = picture
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                let slots = vec!["?"; picture.len()].join(",");
                conn.execute(
                    &format!("INSERT INTO picture({columns}) VALUES ({slots}) ON CONFLICT(hash) DO NOTHING"),
                    rusqlite::params_from_iter(picture.iter().map(|(_, value)| value)),
                )?;
            }
            let tools = m.tool_calls.as_ref().map(Value::to_string);
            let attachment = m.attachment.as_ref().map(Value::to_string);
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![
                &m.id,
                &m.channel,
                &m.author,
                &m.text,
                &tools,
                &attachment,
                &m.at,
                &m.reply_to,
            ];
            let mut names = COLUMNS.to_owned();
            let mut slots = String::new();
            for (name, value) in &self.extra {
                names.push_str(", ");
                names.push_str(name);
                slots.push_str(", ?");
                values.push(value);
            }
            conn.execute(
                &format!("INSERT INTO message({names})
                 VALUES (CASE WHEN EXISTS(SELECT 1 FROM message WHERE id = ?1) THEN NULL ELSE ?1 END,
                         ?2, ?3, ?4, ?5, ?6, ?7,
                         (SELECT id FROM message WHERE id = ?8 AND channel = ?2){slots})"),
                values.as_slice(),
            )?;
            let id = MessageId(conn.last_insert_rowid());
            // A withdrawal during regeneration could not mark this absent row.
            conn.execute(
                "UPDATE message SET context_hidden=1 WHERE id=?1 AND
                 (SELECT context_epoch FROM channel WHERE id=?2) <> ?3",
                (id, m.channel, self.context_epoch),
            )?;
            for (mut key, mut value) in self.scenes {
                if id != m.id {
                    key = key.replacen(&format!(".{:020}.", m.id.0), &format!(".{:020}.", id.0), 1);
                    // Preserve future fields and unknown visibility policies.
                    if let Ok(Value::Object(mut data)) = serde_json::from_str(&value) {
                        data.insert("anchor".into(), id.0.into());
                        value = serde_json::to_string(&data)?;
                    }
                }
                conn.execute(
                    "INSERT OR IGNORE INTO settings(key,value) VALUES (?1,?2)",
                    (key, value),
                )?;
            }
            // A new rowid must not mark intervening messages as read.
            if self.was_read {
                conn.execute(
                    "UPDATE channel SET read_up_to = max(coalesce(read_up_to, ?2), ?2)
                     WHERE id = ?1 AND NOT EXISTS (
                         SELECT 1 FROM message WHERE channel = ?1 AND id >= ?3 AND id < ?2
                     )",
                    (m.channel, id, m.id),
                )?;
            }
            get(conn, id)
        })
    }
}
