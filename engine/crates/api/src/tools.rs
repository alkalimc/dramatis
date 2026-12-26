//! Tool argument types and the JSON schemas the model sees, derived from them.
//!
//! Two lists. The **shared** list sits in the static prefix every person's session starts
//! with, so it is byte-identical across the whole roster and forms one cache line; which
//! calls a given person may make is checked where the call executes, never by varying the
//! list. The **host** list sits only in the host's own session.
//!
//! Things the model never supplies, because the harness fills them: the searching person
//! (`as_person`) and a memory's audience.
//!
//! Serialization is deterministic (keys sorted at every level): these bytes are part of a
//! cached prefix, and a reordered key is a cache miss for every session.

use std::collections::BTreeMap;

use schemars::transform::RestrictFormats;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::endpoints::WireApi;
use crate::types::Mode;

// ---- shared ----

/// Some transports quote numeric fields. Accept only unsigned decimal
/// integers and keep the same range checks in both dispatch paths.
fn optional_count<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Count {
        Number(u8),
        Text(String),
    }
    Option::<Count>::deserialize(d)?
        .map(|n| match n {
            Count::Number(n) => Ok(n),
            Count::Text(s) if s.bytes().all(|b| b.is_ascii_digit()) => {
                s.parse().map_err(serde::de::Error::custom)
            }
            Count::Text(_) => Err(serde::de::Error::custom("expected a nonnegative integer")),
        })
        .transpose()
}

/// Search local sources by keyword. Results have a title, source, snippet and id.
/// Use get_chunk with that id for exact wording or context. Memories are already complete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Search {
    /// What to look for, in plain words.
    #[serde(alias = "q")]
    pub query: String,
    /// Only passages about these people (roster ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persons: Option<Vec<String>>,
    /// Maximum results, from 1 to 8. Defaults to 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "optional_count")]
    #[schemars(with = "Option<u8>", range(min = 1, max = 8))]
    pub limit: Option<u8>,
}

/// Open one local search result by id. Returns full text and optional adjacent passages in reading order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetChunk {
    /// The exact id from a search result, or the id inside [#id].
    #[serde(alias = "ref_id")]
    pub id: String,
    /// How many adjacent passages to include on each side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "optional_count")]
    #[schemars(with = "Option<u8>", range(min = 0, max = 3))]
    pub neighbours: Option<u8>,
}

/// Ask a colleague to join this conversation, when the matter is clearly outside what you
/// know or can do; anything you can answer yourself, you answer. Give a person, or a topic
/// to find one by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestJoin {
    /// Roster id of the colleague.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// What they should know about, when you do not know who.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
}

/// Ask the host to arrange something for the user: a way to talk to colleagues you point
/// the user to, or a group with some colleagues. You help the user yourself first; this is
/// for matters clearly outside what you know or can do, or when the user asks for someone
/// or a group. The user is only shown the suggestion and decides; nothing happens before.
/// Give exactly one of `find` and `group`, at most once per reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskHost {
    /// Names or roster ids of the colleagues you suggest the user goes to, at most three:
    /// the ones your reply names for this. In a group, the host's name has the user invite
    /// the host into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub find: Option<Vec<String>>,
    /// Roster ids of colleagues for the host to propose a group with, besides you; you are
    /// included. Start small: a few people who matter for the matter at hand; more can be
    /// invited later. To continue a group you already have with them, give its name as the
    /// purpose; any other purpose makes a new group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub group: Option<Vec<String>>,
    /// Optional: what it is for, in one short line (about sixty characters), for example
    /// "plan a birthday party". Whoever the user goes to, or every member, is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

/// Close the conversation: what to remember from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wrapup {
    /// What will still be worth knowing days from now, each of one class: a lasting fact
    /// about the user, a plan (what was agreed or promised, with its time), or an event (a
    /// concrete thing that happened between you); one or two short lines. Empty is the
    /// normal result of an ordinary chat. Not what was said in this conversation, greetings,
    /// reminders, or anything already among the memories shown.
    #[serde(default)]
    pub facts: Vec<WrapupFact>,
    /// The open plans you were shown, each once: done, dropped or still open, as the
    /// conversation went. Leave out when none were shown.
    #[serde(default)]
    pub plans: Vec<PlanReport>,
    /// Only for clear cruelty, insult, humiliation or betrayal aimed at a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hurt: Option<Hurt>,
    /// A summary of the conversation so far, when asked for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WrapupFact {
    pub kind: WrapupKind,
    /// One short sentence.
    pub text: String,
    /// For a plan: when it is due, ISO 8601 date or date-time, in the calendar the context
    /// line shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// For a plan: who is to do it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<PlanOwner>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WrapupKind {
    /// A lasting circumstance of the user: a preference, a situation, someone close.
    Fact,
    /// Something agreed or promised for a time.
    Plan,
    /// A concrete thing that happened between you and the user.
    Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanOwner {
    /// The user is to do it.
    User,
    /// The person is to do it.
    Person,
    /// Both of them.
    Both,
}

/// What the conversation said of one open plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanReport {
    /// The number the plan was listed with.
    pub id: u32,
    pub state: PlanState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    /// It has been carried out.
    Done,
    /// It is called off.
    Dropped,
    /// Nothing settled it.
    Open,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Hurt {
    /// Roster id of the person it was aimed at; needed only in a group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// The user's words, quoted exactly.
    pub quote: String,
}

// ---- host ----

/// What changed since the user last looked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Digest {}

/// Find people who know about a subject. When the subject is one person (a name, an alias,
/// or a description that fits one person on the roster) only that person is offered. The
/// user is shown a way to talk to them (asked in a group, a way to invite them into it);
/// you cannot move the user yourself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindPeople {
    /// The subject, in plain words. The one the user picks is told it as the reason.
    #[serde(rename = "query", alias = "topic", alias = "q")]
    pub topic: String,
}

/// Start a group conversation among two or more people; start small, with a few people who
/// matter for the matter at hand, and invite more later. One person is never a group: the
/// user is then only shown a way to talk to them. The result gives the group id when one
/// was made, and the user is shown a way to open it; you cannot move the user yourself.
/// To continue a group you already have with the same people, give its name as the
/// purpose; any other purpose makes a new group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateGroup {
    /// Roster ids, at least two.
    #[schemars(length(min = 1))]
    pub members: Vec<String>,
    /// Why the group exists, in one short line (about sixty characters), for example
    /// "plan a birthday party". Every member is told. Leave out for casual talk.
    #[serde(default, alias = "topic", skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

/// Change whether a person or a group may speak unprompted. Only when the user asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetMode {
    pub target_kind: TargetKind,
    /// Roster id, or group id.
    pub target: String,
    pub mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Person,
    Group,
}

/// Same input contract. The host searches the archive without private memories.
pub type HostSearch = Search;

/// Save a note visible to everyone only when the user asks. Copy their exact words from this message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostRemember {
    /// A verbatim excerpt of the current user message.
    pub text: String,
}

/// List the user's conversations, most recent first, each with its id (for set_mode and
/// recent). The user is shown a way to open each; you cannot move the user yourself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListChannels {}

/// Set a reminder for the user: a promise with a due date. With a person, that person
/// brings it up as their opening when it falls due. Without one the reminder is yours:
/// when it falls due you take a turn, do what it says and tell the user. Only when the
/// user asks. At most twenty are pending at once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Promise {
    /// What is promised, as one short sentence.
    pub text: String,
    /// When it is due: an ISO 8601 date or date-time in the calendar the context line
    /// shows, for example 2026-12-24 or 2026-12-24T18:00.
    pub due: String,
    /// Roster id of the person who brings it up when it is due. Leave out for a reminder
    /// that is yours to act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

/// Say one thing in a group conversation you are a member of, by the id `list_channels`
/// shows. It appears there as your message and the members answer. Only when the user
/// asked for it or a reminder of yours calls for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Post {
    /// The group id, as listed.
    pub channel: String,
    /// What you say there, as one short message.
    pub text: String,
    /// To answer one particular earlier line there: its id as `recent` showed it, such as
    /// msg12. Leave out for a plain message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Whether you get a turn to tell the user what the members answered. Defaults to yes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_back: Option<bool>,
}

/// Who has a birthday on a day, from the roster. Search cannot answer this.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Birthdays {
    /// The day, as month and day (MM-DD) or a full date in the calendar the context line
    /// shows. Leave out for today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
}

/// Read the last few lines of one conversation, by the id `list_channels` shows, or the
/// user's direct chat with a person, by name. Use it before saying what happened or in what
/// order. No memories are included. Give exactly one of `channel` and `person`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Recent {
    /// The conversation id, as listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// A person's name or roster id: reads the user's direct chat with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

// ---- dispatch ----

/// A parsed call from a person's session.
#[derive(Debug, Clone, PartialEq)]
pub enum SharedCall {
    Search(Search),
    GetChunk(GetChunk),
    RequestJoin(RequestJoin),
    AskHost(AskHost),
    Wrapup(Wrapup),
}

/// A parsed call from the host's session.
#[derive(Debug, Clone, PartialEq)]
pub enum HostCall {
    Digest(Digest),
    FindPeople(FindPeople),
    CreateGroup(CreateGroup),
    SetMode(SetMode),
    Search(HostSearch),
    GetChunk(GetChunk),
    Remember(HostRemember),
    ListChannels(ListChannels),
    Promise(Promise),
    Recent(Recent),
    Post(Post),
    Birthdays(Birthdays),
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("unknown tool `{0}`")]
    Unknown(String),
    #[error("bad arguments for `{tool}`: {source}")]
    Arguments {
        tool: String,
        source: serde_json::Error,
    },
}

fn args<T: for<'de> Deserialize<'de>>(tool: &str, raw: &str) -> Result<T, CallError> {
    // Some endpoints send `""` for a tool with no parameters.
    let raw = if raw.trim().is_empty() { "{}" } else { raw };
    serde_json::from_str(raw).map_err(|source| CallError::Arguments {
        tool: tool.to_owned(),
        source,
    })
}

impl SharedCall {
    /// Parse a tool call as the endpoint returned it: a name and a JSON argument string.
    pub fn parse(name: &str, raw: &str) -> Result<Self, CallError> {
        Ok(match name {
            "search" => Self::Search(args(name, raw)?),
            "get_chunk" => Self::GetChunk(args(name, raw)?),
            "request_join" => Self::RequestJoin(args(name, raw)?),
            "ask_host" => Self::AskHost(args(name, raw)?),
            "wrapup" => Self::Wrapup(args(name, raw)?),
            _ => return Err(CallError::Unknown(name.to_owned())),
        })
    }
}

impl HostCall {
    pub fn parse(name: &str, raw: &str) -> Result<Self, CallError> {
        Ok(match name {
            "digest" => Self::Digest(args(name, raw)?),
            "find_people" => Self::FindPeople(args(name, raw)?),
            "create_group" => Self::CreateGroup(args(name, raw)?),
            "set_mode" => Self::SetMode(args(name, raw)?),
            "search" => Self::Search(args(name, raw)?),
            "get_chunk" => Self::GetChunk(args(name, raw)?),
            "remember" => Self::Remember(args(name, raw)?),
            "list_channels" => Self::ListChannels(args(name, raw)?),
            "promise" => Self::Promise(args(name, raw)?),
            "recent" => Self::Recent(args(name, raw)?),
            "post" => Self::Post(args(name, raw)?),
            "birthdays" => Self::Birthdays(args(name, raw)?),
            _ => return Err(CallError::Unknown(name.to_owned())),
        })
    }
}

// ---- schemas ----

/// One tool as offered to a model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Replacement tool descriptions keyed `tool.<name>` for the shared list and
/// `tool.host.<name>` for the host list (the two share names but not meaning). A parameter's
/// description is keyed `<tool key>.<param>`, and a parameter inside an object or a list of
/// objects `<tool key>.<param>.<inner>`. Missing keys keep the neutral English default,
/// which is the doc comment.
pub type Descriptions = BTreeMap<String, String>;

fn spec<T: JsonSchema>(key: &str, name: &'static str, overrides: &Descriptions) -> ToolSpec {
    let generator = SchemaSettings::draft2020_12()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        // `uint8` and friends are schemars' own formats; strict endpoints reject them.
        .with_transform({
            let mut only_standard = RestrictFormats::default();
            only_standard.infer_from_meta_schema = false;
            only_standard
        })
        .into_generator();
    let mut parameters = generator.into_root_schema_for::<T>().to_value();
    let obj = parameters
        .as_object_mut()
        .expect("tool arguments are objects");
    let default = obj
        .remove("description")
        .and_then(|d| d.as_str().map(str::to_owned));
    obj.remove("title");
    // An argument-less tool still needs an explicit empty object for some endpoints.
    obj.entry("properties").or_insert_with(|| json!({}));
    describe_params(&mut parameters, &format!("{key}.{name}"), overrides);
    parameters.sort_all_objects();
    let description = overrides
        .get(&format!("{key}.{name}"))
        .cloned()
        .or(default)
        .unwrap_or_default();
    ToolSpec {
        name: name.to_owned(),
        description,
        parameters,
    }
}

/// Replace the description of each property of `schema` that has an override under `prefix`,
/// then look inside objects and lists of objects.
fn describe_params(schema: &mut Value, prefix: &str, overrides: &Descriptions) {
    let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for (param, prop) in props {
        let key = format!("{prefix}.{param}");
        if let (Some(text), Some(obj)) = (overrides.get(&key), prop.as_object_mut()) {
            obj.insert("description".into(), Value::String(text.clone()));
        }
        match prop.get_mut("items") {
            Some(items) => describe_params(items, &key, overrides),
            None => describe_params(prop, &key, overrides),
        }
    }
}

/// The list in every person's session, in a fixed order.
pub fn shared_tools(overrides: &Descriptions) -> Vec<ToolSpec> {
    vec![
        spec::<Search>("tool", "search", overrides),
        spec::<GetChunk>("tool", "get_chunk", overrides),
        spec::<RequestJoin>("tool", "request_join", overrides),
        spec::<Wrapup>("tool", "wrapup", overrides),
        spec::<AskHost>("tool", "ask_host", overrides),
    ]
}

/// The list in the host's session, in a fixed order.
pub fn host_tools(overrides: &Descriptions) -> Vec<ToolSpec> {
    vec![
        spec::<Digest>("tool.host", "digest", overrides),
        spec::<FindPeople>("tool.host", "find_people", overrides),
        spec::<CreateGroup>("tool.host", "create_group", overrides),
        spec::<SetMode>("tool.host", "set_mode", overrides),
        spec::<HostSearch>("tool.host", "search", overrides),
        spec::<GetChunk>("tool.host", "get_chunk", overrides),
        spec::<HostRemember>("tool.host", "remember", overrides),
        spec::<ListChannels>("tool.host", "list_channels", overrides),
        spec::<Promise>("tool.host", "promise", overrides),
        spec::<Recent>("tool.host", "recent", overrides),
        spec::<Post>("tool.host", "post", overrides),
        spec::<Birthdays>("tool.host", "birthdays", overrides),
    ]
}

/// The `tools` array in the request shape of the given wire API.
pub fn to_wire(tools: &[ToolSpec], wire: WireApi) -> Value {
    let mut out = Value::Array(
        tools
            .iter()
            .map(|t| match wire {
                WireApi::Chat => json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    },
                }),
                WireApi::Responses => json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }),
                WireApi::Messages => json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                }),
            })
            .collect(),
    );
    out.sort_all_objects();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_person_and_paths_are_never_model_arguments() {
        for t in shared_tools(&Descriptions::new())
            .iter()
            .chain(&host_tools(&Descriptions::new()))
        {
            let props = t.parameters["properties"].as_object().unwrap();
            for forbidden in ["as_person", "audience", "path", "note_path", "turns_left"] {
                assert!(
                    !props.contains_key(forbidden),
                    "{} exposes {forbidden}",
                    t.name
                );
            }
            assert!(!t.description.is_empty(), "{} has no description", t.name);
            let text = t.parameters.to_string();
            assert!(!text.contains("$ref"), "{} is not inlined", t.name);
            assert!(
                !text.contains("\"format\""),
                "{} has a non-standard format",
                t.name
            );
        }
    }

    #[test]
    fn parses_calls_and_rejects_unknowns() {
        let call = SharedCall::parse(
            "wrapup",
            r#"{"facts":[{"kind":"plan","text":"t","due":"2026-01-02","owner":"user"}],"plans":[{"id":4,"state":"done"}],"hurt":{"quote":"q"}}"#,
        )
        .unwrap();
        let SharedCall::Wrapup(w) = call else {
            panic!()
        };
        assert_eq!(w.facts[0].kind, WrapupKind::Plan);
        assert_eq!(w.facts[0].owner, Some(PlanOwner::User));
        assert_eq!(
            w.plans,
            [PlanReport {
                id: 4,
                state: PlanState::Done
            }]
        );
        assert_eq!(w.summary, None);

        assert!(matches!(
            HostCall::parse("digest", ""),
            Ok(HostCall::Digest(_))
        ));
        assert!(matches!(
            SharedCall::parse("digest", "{}"),
            Err(CallError::Unknown(_))
        ));
        assert!(matches!(
            SharedCall::parse("request_join", r#"{"person":"p","turns":2}"#),
            Err(CallError::Arguments { .. })
        ));
        assert!(matches!(
            SharedCall::parse("report", r#"{"text":"t"}"#),
            Err(CallError::Unknown(_))
        ));
        assert!(matches!(
            HostCall::parse(
                "set_mode",
                r#"{"target_kind":"group","target":"g","mode":"frozen"}"#
            ),
            Ok(HostCall::SetMode(SetMode {
                mode: Mode::Frozen,
                ..
            }))
        ));
    }

    #[test]
    fn description_seam() {
        let mut o = Descriptions::new();
        o.insert("tool.search".into(), "override".into());
        let shared = shared_tools(&o);
        assert_eq!(shared[0].description, "override");
        assert_ne!(shared[1].description, "override");
        assert_ne!(host_tools(&o)[4].description, "override");
        o.insert("tool.host.search".into(), "host override".into());
        assert_eq!(host_tools(&o)[4].description, "host override");
    }

    #[test]
    fn parameter_description_seam() {
        let plain = shared_tools(&Descriptions::new());
        let mut o = Descriptions::new();
        o.insert("tool.search.query".into(), "param override".into());
        o.insert("tool.wrapup.facts.due".into(), "nested override".into());
        o.insert("tool.host.search.persons".into(), "host param".into());
        let shared = shared_tools(&o);
        assert_eq!(
            shared[0].parameters["properties"]["query"]["description"],
            "param override"
        );
        assert_ne!(
            plain[0].parameters["properties"]["query"]["description"],
            "param override"
        );
        assert_eq!(
            shared[3].parameters["properties"]["facts"]["items"]["properties"]["due"]["description"],
            "nested override"
        );
        // The same parameter name in the other list is untouched.
        assert_ne!(
            shared[0].parameters["properties"]["persons"]["description"],
            "host param"
        );
        let host = host_tools(&o);
        assert_eq!(
            host[4].parameters["properties"]["persons"]["description"],
            "host param"
        );
        assert_ne!(
            host[4].parameters["properties"]["query"]["description"],
            "param override"
        );
    }

    #[test]
    fn wire_shapes() {
        let tools = shared_tools(&Descriptions::new());
        let chat = to_wire(&tools, WireApi::Chat);
        assert_eq!(chat[0]["function"]["name"], "search");
        let resp = to_wire(&tools, WireApi::Responses);
        assert_eq!(resp[3]["name"], "wrapup");
        // Same bytes every time: part of a cached prefix.
        assert_eq!(chat.to_string(), to_wire(&tools, WireApi::Chat).to_string());
    }
}
