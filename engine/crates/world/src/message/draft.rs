//! A streamed reply's reservation and conditional write operations.

use super::{
    Actor, ChannelId, Connection, Error, Message, MessageId, Result, Value, append, get,
    set_reply_to,
};

const MARKER: &str = "_sermo_draft";

impl Message {
    /// Older writers reserve a bare empty row, newer ones attach an owner marker.
    /// A picture-only user message is a complete message.
    pub(crate) fn is_draft(&self) -> bool {
        self.text.is_empty()
            && self.tool_calls.is_none()
            && match &self.attachment {
                Some(meta) => meta.get(MARKER).is_some(),
                None => self.author != Actor::User,
            }
    }
}

/// A stream owns one empty row until it is completed or discarded.
/// SQLite can reuse a removed rowid even in the same millisecond. The
/// short-lived marker travels in the existing v11 attachment object so
/// even another process reserving an identical row has a different owner.
#[derive(Debug)]
pub struct Draft {
    id: MessageId,
    channel: ChannelId,
    author: Actor,
    at: i64,
    marker: String,
}

impl Draft {
    pub fn start(conn: &Connection, channel: ChannelId, author: &Actor, at: i64) -> Result<Self> {
        let token: String = conn.query_row("SELECT hex(randomblob(16))", [], |r| r.get(0))?;
        let marker = serde_json::json!({(MARKER): token});
        let id = append(conn, channel, author, "", None, Some(&marker), at)?;
        Ok(Self {
            id,
            channel,
            author: author.clone(),
            at,
            marker: marker.to_string(),
        })
    }

    pub fn id(&self) -> MessageId {
        self.id
    }

    // Refuse to overwrite an attachment another writer extended, even
    // when the reserved field is still present.
    const OWNED: &str = "id = ?1 AND channel = ?2 AND author = ?3 AND at = ?4
        AND attachment = ?5 AND text = '' AND tool_calls IS NULL AND reply_to IS NULL";

    pub fn complete(
        &self,
        conn: &Connection,
        text: &str,
        tool_calls: Option<&Value>,
        attachment: Option<&Value>,
        reply_to: Option<MessageId>,
    ) -> Result<Message> {
        crate::atomic(conn, |conn| {
            let written = conn.execute(
                &format!(
                    "UPDATE message SET text = ?6, tool_calls = ?7, attachment = ?8 WHERE {}",
                    Self::OWNED
                ),
                (
                    self.id,
                    self.channel,
                    &self.author,
                    self.at,
                    &self.marker,
                    text,
                    tool_calls.map(Value::to_string),
                    attachment.map(Value::to_string),
                ),
            )?;
            if written != 1 {
                return Err(Error::Invalid("the reply draft changed".into()));
            }
            if let Some(target) = reply_to {
                set_reply_to(conn, self.id, target)?;
            }
            get(conn, self.id)
        })
    }

    /// False means the row no longer belongs to the stream.
    pub fn discard(&self, conn: &Connection) -> Result<bool> {
        crate::atomic(conn, |conn| {
            let removed = conn.execute(
                &format!("DELETE FROM message WHERE {}", Self::OWNED),
                (self.id, self.channel, &self.author, self.at, &self.marker),
            )? == 1;
            if removed {
                super::repair_read_position(conn, self.channel, self.id)?;
            }
            Ok(removed)
        })
    }
}
