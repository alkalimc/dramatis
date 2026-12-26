//! A model call in protocol-neutral terms: the session log's entries as stored, and the
//! [`model::Request`] built from a segment.
//!
//! The log stores [`model::Message`]s, serialised one per entry. A provider-native block
//! (a thinking block with its signature, a reasoning item) is kept as the JSON value it
//! arrived as. The model service decides which blocks it can replay.

use model::{Effort, Message, Part, Request, Role, SystemBlock, ToolChoice};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use api::views::ImagePart as Image;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredRole {
    User,
    Assistant,
    Tool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case")]
enum StoredPart {
    Text {
        text: String,
    },
    Image {
        mime: String,
        data: String,
    },
    ToolCall {
        id: String,
        name: String,
        args_json: String,
    },
    ToolResult {
        call_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    Native {
        block: Value,
    },
}

/// One appended entry of a session log.
#[derive(Serialize, Deserialize)]
struct Stored {
    role: StoredRole,
    parts: Vec<StoredPart>,
}

pub fn to_bytes(m: &Message) -> Vec<u8> {
    let stored = Stored {
        role: match m.role {
            Role::User => StoredRole::User,
            Role::Assistant => StoredRole::Assistant,
            Role::Tool => StoredRole::Tool,
        },
        parts: m
            .parts
            .iter()
            .map(|p| match p {
                Part::Text(t) => StoredPart::Text { text: t.clone() },
                Part::Image { mime, data } => StoredPart::Image {
                    mime: mime.clone(),
                    data: data.clone(),
                },
                Part::ToolCall {
                    id,
                    name,
                    args_json,
                } => StoredPart::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    args_json: args_json.clone(),
                },
                Part::ToolResult {
                    call_id,
                    content,
                    is_error,
                } => StoredPart::ToolResult {
                    call_id: call_id.clone(),
                    content: content.clone(),
                    is_error: *is_error,
                },
                Part::Native(v) => StoredPart::Native { block: v.clone() },
            })
            .collect(),
    };
    serde_json::to_vec(&stored).expect("entries serialise")
}

pub fn parse(bytes: &[u8]) -> Option<Message> {
    let stored: Stored = serde_json::from_slice(bytes).ok()?;
    Some(Message {
        role: match stored.role {
            StoredRole::User => Role::User,
            StoredRole::Assistant => Role::Assistant,
            StoredRole::Tool => Role::Tool,
        },
        parts: stored
            .parts
            .into_iter()
            .map(|p| match p {
                StoredPart::Text { text } => Part::Text(text),
                StoredPart::Image { mime, data } => Part::Image { mime, data },
                StoredPart::ToolCall {
                    id,
                    name,
                    args_json,
                } => Part::ToolCall {
                    id,
                    name,
                    args_json,
                },
                StoredPart::ToolResult {
                    call_id,
                    content,
                    is_error,
                } => Part::ToolResult {
                    call_id,
                    content,
                    is_error,
                },
                StoredPart::Native { block } => Part::Native(block),
            })
            .collect(),
    })
}

/// A user entry: the words, then the image if there is one.
pub fn user(text: &str, image: Option<&Image>) -> Message {
    let mut m = Message::user(text);
    if let Some(i) = image {
        m.parts.push(Part::Image {
            mime: i.mime.clone(),
            data: i.data_base64.clone(),
        });
    }
    m
}

/// The entries with `text` taken out of the harness's own text (the user's and the
/// harness's entries; a reply is never touched).
pub fn without_text(messages: &[Message], text: &str) -> Vec<Message> {
    let cut = format!("\n\n{}", text.trim_end());
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if m.role != Role::Assistant {
                for p in &mut m.parts {
                    if let Part::Text(t) = p {
                        *t = t.replace(&cut, "");
                    }
                }
            }
            m
        })
        .collect()
}

/// Apply the bound model's capabilities to the per-call copy only. Old
/// messages (including cold replays) may have been saved under other limits.
/// Return whether any image will reach this model.
pub(crate) fn adapt_pictures(
    messages: &mut [Message],
    model: &api::endpoints::Model,
    refused_before: bool,
    params: &media::picture::Picture,
    describe: impl FnOnce() -> String,
) -> bool {
    let note = std::cell::LazyCell::new(describe);
    let last = messages.len().saturating_sub(1);
    let mut sent = false;
    for (i, message) in messages.iter_mut().enumerate() {
        for part in &mut message.parts {
            let Part::Image { mime, data } = part else {
                continue;
            };
            if model.sees() && (!refused_before || i == last) {
                if model
                    .max_image_bytes
                    .is_none_or(|n| data.len() <= n as usize)
                {
                    sent = true;
                    continue;
                }
                let image = Image {
                    mime: std::mem::take(mime),
                    data_base64: std::mem::take(data),
                };
                if let Ok((scaled, _)) =
                    media::picture::prepare(image, params, model.max_image_bytes)
                {
                    *mime = scaled.mime;
                    *data = scaled.data_base64;
                    sent = true;
                    continue;
                }
            }
            *part = Part::Text((*note).clone());
        }
    }
    sent
}

/// A tool's output for one call.
pub fn tool_result_part(call_id: &str, output: String) -> Part {
    Part::ToolResult {
        call_id: call_id.to_owned(),
        content: output,
        is_error: false,
    }
}

/// A call's output when it failed or never ran: an answer for every call keeps the log
/// one every endpoint accepts.
pub fn failed_tool_result(call_id: &str) -> Part {
    Part::ToolResult {
        call_id: call_id.to_owned(),
        content: "The tool did not finish.".to_owned(),
        is_error: true,
    }
}

/// The outputs of one reply's calls: one entry, so the messages wire gets them in the
/// single user turn it requires.
pub fn tool_results(parts: Vec<Part>) -> Message {
    Message {
        role: Role::Tool,
        parts,
    }
}

/// The text the harness or the user put in a log: what material and ids are counted
/// from. Replies are the model's and are not material; an attached image is not text.
pub fn harness_texts(m: &Message) -> impl Iterator<Item = &str> {
    let harness = m.role != Role::Assistant;
    m.parts.iter().filter_map(move |p| match p {
        Part::Text(t) if harness => Some(t.as_str()),
        Part::ToolResult { content, .. } if harness => Some(content.as_str()),
        _ => None,
    })
}

/// Host tools that read across channels or publish a note outside the group.
pub fn private_host_tool(name: &str) -> bool {
    matches!(name, "recent" | "list_channels" | "digest" | "remember")
}

/// Extract full material blocks in the format written by `assemble`. A recommendation
/// ends with a citation and a repeat consists of just the id. Neither supplies a body.
pub fn full_ids(text: &str) -> impl Iterator<Item = &str> {
    material_ids(text, None)
}

pub(crate) fn material_ids<'a>(
    text: &'a str,
    terms: Option<&[String]>,
) -> impl Iterator<Item = &'a str> {
    let mut lines = text.lines().peekable();
    std::iter::from_fn(move || {
        while let Some(line) = lines.next() {
            let Some((id, heading)) = line.strip_prefix("[#").and_then(|s| s.split_once(']'))
            else {
                continue;
            };
            if id.is_empty()
                || id.contains([',', ' ', '['])
                || id
                    .strip_prefix("msg")
                    .is_some_and(|n| n.parse::<i64>().is_ok())
            {
                continue;
            }
            if heading.starts_with(" [excerpt] ") {
                // A different passage of this unit may answer the new question.
                if let Some(terms) = terms {
                    let visible = heading.to_ascii_lowercase();
                    if !terms
                        .iter()
                        .all(|t| visible.contains(&t.to_ascii_lowercase()))
                    {
                        continue;
                    }
                    return Some(id);
                }
                continue;
            }
            let fact = id
                .strip_prefix('m')
                .is_some_and(|n| n.parse::<i64>().is_ok());
            if fact && !heading.trim().is_empty()
                || !fact && lines.peek().is_some_and(|next| !next.trim().is_empty())
            {
                return Some(id);
            }
        }
        None
    })
}

/// What must stay byte-identical for a segment's lifetime.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub identity: model::Identity,
    /// The session's one reasoning value (an effort level); `None` sends nothing.
    pub reasoning: Option<String>,
    pub tools: Vec<api::tools::ToolSpec>,
    /// What the user-name placeholder became in this segment's bytes.
    pub user: String,
    /// The user's bio as this segment's bytes carry it (empty: none).
    pub about: String,
}

/// A segment's `shape` column: the shape with the tool list as a digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredShape {
    #[serde(flatten)]
    pub identity: model::Identity,
    /// Earlier group logs may contain private host tool results.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projected: bool,
    /// Plans described as pending in this frozen prefix, not in later messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<i64>,
    pub reasoning: Option<String>,
    pub tools: String,
    pub user: String,
    /// Absent in segments written before bios existed: none.
    #[serde(default)]
    pub about: String,
}

impl Shape {
    pub fn stored(&self) -> StoredShape {
        StoredShape {
            identity: self.identity.clone(),
            projected: true,
            pending: Vec::new(),
            reasoning: self.reasoning.clone(),
            tools: digest(&serde_json::to_vec(&self.tools).expect("tools serialise")),
            user: self.user.clone(),
            about: self.about.clone(),
        }
    }

    pub(crate) fn to_json_with_pending(&self, pending: Vec<i64>) -> String {
        let mut stored = self.stored();
        stored.pending = pending;
        serde_json::to_string(&stored).expect("shape serialises")
    }

    pub fn parse(s: &str) -> Option<StoredShape> {
        serde_json::from_str(s).ok()
    }
}

impl StoredShape {
    /// Whether the segment's bytes already say who the user is, as `names` has it now.
    pub fn knows(&self, names: &crate::text::Names) -> bool {
        self.user == names.user() && self.about == names.about().unwrap_or_default()
    }
}

/// FNV-1a, 64 bits, hex: enough to tell two tool lists apart.
fn digest(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// One call on a segment. The forced-tool choice is the only thing that may differ
/// between calls on the same log.
#[derive(Debug, Clone)]
pub struct Call<'a> {
    pub shape: &'a Shape,
    /// The segment id: the same for every call on one log.
    pub cache_key: String,
    /// Blocks A, B and C; empty ones are not sent.
    pub system: [&'a str; 3],
    pub messages: &'a [Message],
    pub choice: ToolChoice,
}

/// Every tool call answered: a call without an output gets an error output right after its
/// reply, in the same entry as the outputs it has. The log itself is left as it is.
fn close_calls(messages: Vec<Message>) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut iter = messages.into_iter().peekable();
    while let Some(m) = iter.next() {
        let ids: Vec<String> = m
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        out.push(m);
        if ids.is_empty() {
            continue;
        }
        let mut results = match iter.peek() {
            Some(n) if n.role == Role::Tool => iter.next().unwrap(),
            _ => tool_results(Vec::new()),
        };
        let missing: Vec<Part> = ids
            .iter()
            .filter(|id| {
                !results
                    .parts
                    .iter()
                    .any(|p| matches!(p, Part::ToolResult { call_id, .. } if call_id == *id))
            })
            .map(|id| failed_tool_result(id))
            .collect();
        results.parts.extend(missing);
        if !results.parts.is_empty() {
            out.push(results);
        }
    }
    out
}

/// A and B are stable prefixes. The model service chooses which hints fit
/// the endpoint and which parts of the history it can replay.
pub fn build(call: &Call<'_>) -> Request {
    Request {
        system: call
            .system
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty())
            .map(|(i, text)| SystemBlock {
                text: (*text).to_owned(),
                cache_mark: i < 2,
            })
            .collect(),
        messages: close_calls(call.messages.to_vec()),
        tools: model::tools(&call.shape.tools),
        tool_choice: call.choice.clone(),
        effort: call.shape.reasoning.as_deref().and_then(Effort::parse),
        max_output: None,
        cache_key: Some(call.cache_key.clone()),
        output_schema: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> Shape {
        Shape {
            identity: serde_json::from_str(r#"{"wire":"chat","model":"m"}"#).unwrap(),
            reasoning: Some("high".into()),
            tools: api::tools::shared_tools(&Default::default()),
            user: "u".into(),
            about: String::new(),
        }
    }

    #[test]
    fn previews_and_references_do_not_count_as_a_passage() {
        let text = "- Ann (ann): preview [#one]\n\n[#two]\n\n[#three] header\nbody\n\n[#four]\nbody\n\n[#m1] fact\n[#msg7] doc\nsaid";
        assert_eq!(full_ids(text).collect::<Vec<_>>(), ["three", "four", "m1"]);
    }

    #[test]
    fn entries_round_trip_byte_for_byte() {
        let raw: Value =
            serde_json::from_str(r#"{"type":"thinking","thinking":"","signature":"s1=="}"#)
                .unwrap();
        let msgs = [
            user(
                "hi \"there\"",
                Some(&Image {
                    mime: "image/png".into(),
                    data_base64: "AAAA".into(),
                }),
            ),
            Message::assistant(vec![
                Part::Native(raw.clone()),
                Part::Text("Yes.".into()),
                Part::ToolCall {
                    id: "c1".into(),
                    name: "search".into(),
                    args_json: "{\"query\": \"x\"}".into(),
                },
            ]),
            tool_results(vec![tool_result_part("c1", "found".into())]),
        ];
        for m in &msgs {
            let bytes = to_bytes(m);
            let back = parse(&bytes).unwrap();
            assert_eq!(&back, m);
            assert_eq!(to_bytes(&back), bytes, "stable bytes");
        }
        let back = parse(&to_bytes(&msgs[1])).unwrap();
        assert_eq!(back.parts[0], Part::Native(raw), "native block kept as is");
        assert_eq!(
            harness_texts(&msgs[0]).collect::<Vec<_>>(),
            ["hi \"there\""]
        );
        assert_eq!(harness_texts(&msgs[1]).count(), 0);
        assert_eq!(harness_texts(&msgs[2]).collect::<Vec<_>>(), ["found"]);
        assert!(parse(b"{\"item\":\"user\",\"text\":\"old\"}").is_none());
    }

    #[test]
    fn unanswered_calls_are_answered_when_the_request_is_built() {
        let call = |id: &str| Part::ToolCall {
            id: id.into(),
            name: "search".into(),
            args_json: "{}".into(),
        };
        let log = [
            Message::user("a"),
            Message::assistant(vec![call("c1"), call("c2")]),
            tool_results(vec![tool_result_part("c1", "found".into())]),
            Message::assistant(vec![call("c3")]),
            Message::user("b"),
        ];
        let sent = close_calls(log.to_vec());
        fn answered(m: &Message) -> Vec<&str> {
            m.parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolResult { call_id, .. } => Some(call_id.as_str()),
                    _ => None,
                })
                .collect()
        }
        assert_eq!(sent.len(), 6);
        assert_eq!(answered(&sent[2]), ["c1", "c2"], "merged into one entry");
        assert_eq!(answered(&sent[4]), ["c3"]);
        assert_eq!(sent[5], log[4]);
        assert_eq!(close_calls(sent.clone()), sent, "idempotent");
    }

    #[test]
    fn old_segment_shapes_keep_their_original_json_fields() {
        let old =
            r#"{"wire":"messages","model":"m","reasoning":null,"tools":"a","user":"u","about":""}"#;
        assert_eq!(
            serde_json::to_string(&Shape::parse(old).unwrap()).unwrap(),
            old
        );
    }

    #[test]
    fn requests_mark_stable_prefixes_and_keep_the_session_settings() {
        let s = shape();
        let msgs = [Message::user("u")];
        let call = |choice| Call {
            shape: &s,
            cache_key: "seg.7".into(),
            system: ["A", "", "C"],
            messages: &msgs,
            choice,
        };
        let r = build(&call(ToolChoice::Auto));
        assert_eq!(
            r.system,
            [
                SystemBlock {
                    text: "A".into(),
                    cache_mark: true
                },
                SystemBlock {
                    text: "C".into(),
                    cache_mark: false
                }
            ]
        );
        assert_eq!(r.cache_key.as_deref(), Some("seg.7"));
        assert_eq!(r.effort, Some(Effort::High));
    }
}
