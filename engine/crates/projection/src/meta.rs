//! What `message.attachment` holds for a message the engine wrote: the reply's
//! citations, how sure retrieval was, whether it retells something. One type, so the side
//! that writes it (the agent) and the side that shows it (the history) cannot drift apart.

use serde::{Deserialize, Serialize};

/// UI action indices count only the actions this build can render. Keep the
/// source offset so a click can patch one field without rewriting its siblings.
pub fn actions(
    value: Option<&serde_json::Value>,
) -> impl Iterator<Item = (usize, api::views::ToolAction)> + '_ {
    value
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, v)| api::views::ToolAction::deserialize(v).ok().map(|a| (i, a)))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageMeta {
    /// The passages the reply cites, in order.
    pub cites: Vec<world::Citation>,
    /// How sure retrieval was about the material the reply had.
    pub confidence: Option<index::Level>,
    /// Who wrote the original of a forwarded message (an actor id).
    pub forwarded_from: Option<String>,
    /// When the original of a message kept in the favorites was written; the message's own
    /// time is when it was saved.
    pub original_at: Option<i64>,
    /// A context line written by the harness, shown as a service line.
    pub service: bool,
    /// Hash of the picture the user attached, which lives in the save (`world::picture`).
    pub picture: Option<String>,
    /// The picture is gone and cannot be shown.
    pub picture_lost: bool,
    /// A picture an older build kept as a file at this path; moved into the save on first
    /// sight (or marked lost when the file is gone).
    pub file: Option<String>,
}

impl MessageMeta {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The meta a stored message carries; none (or unreadable) is the default.
    pub fn of(attachment: Option<&serde_json::Value>) -> Self {
        let Some(v) = attachment else {
            return Self::default();
        };
        // A future confidence level or citation must not erase attribution
        // and turn a forwarded message into an instruction from the user.
        let string = |key: &str| v[key].as_str().map(str::to_owned);
        Self {
            cites: v["cites"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| world::Citation::deserialize(c).ok())
                .collect(),
            confidence: index::Level::deserialize(&v["confidence"]).ok(),
            forwarded_from: string("forwarded_from"),
            original_at: v["original_at"].as_i64(),
            service: v["service"].as_bool().unwrap_or_default(),
            picture: string("picture"),
            picture_lost: v["picture_lost"].as_bool().unwrap_or_default(),
            file: string("file"),
        }
    }
}

/// A message's picture for the UI: a `data:` URL, and whether it was lost. A picture still
/// named by file is moved into the save here, once.
pub(crate) fn picture_of(
    conn: &world::Connection,
    m: &world::message::Message,
    meta: &mut MessageMeta,
) -> (Option<api::types::MediaFile>, bool) {
    if let Some(path) = meta.file.take() {
        let found = std::fs::metadata(&path)
            .is_ok_and(|f| f.len() <= media::UPLOAD_MAX as u64)
            .then(|| std::fs::read(&path).ok())
            .flatten()
            .and_then(|b| media::image_ext(&b).map(|e| (media::image_mime(e), b)));
        match found.and_then(|(mime, b)| world::picture::put(conn, mime, &b).ok()) {
            Some(hash) => meta.picture = Some(hash),
            None => meta.picture_lost = true,
        }
        // Only replace the storage fields. Serializing the projection
        // would strip unknown fields, including nested citation metadata.
        if let Some(mut value) = m.attachment.clone().filter(|v| v.is_object()) {
            value["file"] = serde_json::Value::Null;
            value["picture"] = serde_json::json!(meta.picture);
            value["picture_lost"] = meta.picture_lost.into();
            let _ = world::message::set_attachment(conn, m.id, &value);
        }
    }
    if meta.picture_lost {
        return (None, true);
    }
    let Some(hash) = &meta.picture else {
        return (None, false);
    };
    match world::picture::get(conn, hash) {
        Ok(Some((mime, bytes))) => (
            Some(api::types::MediaFile {
                path: format!("data:{mime};base64,{}", media::base64_encode(&bytes)),
            }),
            false,
        ),
        _ => (None, true),
    }
}

/// What a message shows beyond its own text: who a forwarded copy came from, and the
/// message a reply quotes (gone when that message was taken back).
pub fn links_of(
    conn: &world::Connection,
    m: &world::message::Message,
    meta: &MessageMeta,
) -> (Option<api::types::Author>, Option<api::views::Quote>) {
    let forwarded = meta
        .forwarded_from
        .as_deref()
        .map(|a| crate::convert::author(&world::Actor::parse(a)));
    let quote = m
        .reply_to
        .and_then(|id| world::message::get(conn, id).ok())
        .map(|o| {
            let text = api::cites::strip(&o.text);
            let o_meta = MessageMeta::of(o.attachment.as_ref());
            api::views::Quote {
                id: crate::convert::message_id(o.id),
                author: crate::convert::author(&o.author),
                text: text.chars().take(api::views::QUOTE_CHARS).collect(),
                has_picture: o_meta.picture.is_some() || o_meta.picture_lost,
            }
        });
    (forwarded, quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn future_metadata_does_not_erase_attribution() {
        let v = serde_json::json!({
            "future":true, "confidence":"unknown", "service":true,
            "forwarded_from":"ann","picture":"hash",
            "cites":[{"future":true},{"page":"P","revid":1,"span_from":0,"span_to":3,"chunk_id":"x","optional":1}]
        });
        let m = MessageMeta::of(Some(&v));
        assert_eq!(m.forwarded_from.as_deref(), Some("ann"));
        assert!(m.service && m.confidence.is_none());
        assert_eq!(m.picture.as_deref(), Some("hash"));
        assert_eq!(m.cites.len(), 1);
    }

    #[test]
    fn reads_what_the_writer_stores() {
        let v = serde_json::json!({
            "cites": [{"page": "P", "revid": 3, "span_from": 1, "span_to": 2, "chunk_id": "dialogue:x"}],
            "confidence": "low",
        });
        let m = MessageMeta::of(Some(&v));
        assert_eq!(m.cites[0].chunk_id, "dialogue:x");
        assert_eq!(m.confidence, Some(index::Level::Low));
        assert!(m.forwarded_from.is_none());
        assert!(MessageMeta::of(Some(&serde_json::json!("junk"))).is_empty());
        assert!(MessageMeta::of(None).is_empty());
    }
}
