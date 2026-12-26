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
    /// The picture is unavailable in the save.
    pub picture_lost: bool,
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
            // Only an explicit migration can resolve an old file reference.
            // It stays in the original row so a later import can retry it.
            picture_lost: v["picture_lost"].as_bool().unwrap_or_default()
                || (v["file"].is_string() && !v["picture"].is_string()),
        }
    }
}

/// Only bytes already inside the save can become a picture in the UI.
pub(crate) fn picture_of(
    conn: &world::Connection,
    meta: &MessageMeta,
) -> (Option<api::types::MediaFile>, bool) {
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
pub(crate) fn links_of(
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
