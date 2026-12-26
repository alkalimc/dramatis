//! Conversation hooks and application settings use separate plugin interfaces.
//! Manifest discovery, child processes and their wire protocol stay in the host.

mod exchange;
mod settings;
pub use exchange::*;

pub use settings::{Error, Inactive, InactiveCode, Listing, NoPlugins, Settings};

use serde::Deserialize;
use serde_json::Value;

/// Separates the plugin's name from the tool's in the name the model sees.
pub const TOOL_SEP: &str = "__";

/// A point in the turn where a plugin is consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hook {
    /// Lines for the per-turn harness entry of a turn the user starts.
    Prompt,
    /// A tool's result, before the model reads it.
    ToolResult,
    /// A message was posted, by the user or by anyone answering. Observe only.
    Message,
    /// Visible text only, before the definitive message.
    MessageDelta,
    /// Speaker activity, including completion and cancellation.
    Turn,
    /// Invalidate a removed message or a rewound suffix.
    History,
}

impl Hook {
    pub fn name(self) -> &'static str {
        match self {
            Hook::Prompt => "prompt",
            Hook::ToolResult => "tool_result",
            Hook::Message => "message",
            Hook::MessageDelta => "message_delta",
            Hook::Turn => "turn",
            Hook::History => "history",
        }
    }
}

/// Which sessions are offered a plugin's tool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// The host's session and every person's.
    #[default]
    All,
    /// The host's session only.
    Host,
    /// People's sessions only.
    Persons,
}

impl Audience {
    /// Whether a session of `want` (`Host` or `Persons`) is offered a tool meant for `self`.
    pub fn includes(self, want: Audience) -> bool {
        self == Audience::All || self == want
    }
}

/// Longest message text sent to a plugin, in characters.
pub const MESSAGE_CHARS: usize = 8000;

/// A tool a plugin adds, as the model is offered it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDecl {
    /// `<plugin>__<tool>`.
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Cut to `max` characters.
pub fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Whether `name` has the shape of a plugin tool's (`<plugin>__<tool>`).
pub fn is_tool_name(name: &str) -> bool {
    name.split_once(TOOL_SEP)
        .is_some_and(|(p, t)| !p.is_empty() && !t.is_empty())
}

/// Only an explicit refusal from the plugin may reach the model as an explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    Refused(String),
    Unavailable,
}

/// Capabilities advertised by one opened corpus, independent of speaker and save.
/// Only versions are needed for discovery. Payloads stay with the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackInfo {
    pub name: String,
    pub version: String,
    pub extensions: std::collections::BTreeMap<String, u16>,
}

/// A scoped request can exchange only the calling plugin's portable JSON.
#[derive(Debug)]
pub struct StateUnavailable;

pub trait State {
    fn read(&self, plugin: &str) -> Result<Value, StateUnavailable>;
    fn replace(
        &self,
        plugin: &str,
        expected: &Value,
        version: u16,
        data: &Value,
    ) -> Result<(), StateUnavailable>;
}

/// A snapshot of the speaking turn, independent of the process and world locks.
/// Projection runs on a worker, once per recipient. Only its chosen namespace
/// and the current speaker's record may be included.
pub trait Context: Send + Sync {
    fn pack(&self) -> &PackInfo;
    fn fields(&self, extension: Option<&str>) -> Value;
    fn anchor(&self) -> Option<Anchor> {
        None
    }
    fn live(&self) -> bool {
        true
    }
    /// Only synchronous requests have storage. Notifications never access a database.
    fn state(&self) -> Option<&dyn State> {
        None
    }
}

/// The queue owns its input until all recipients have been served.
pub struct Notification {
    pub hook: Hook,
    pub params: Value,
    pub context: std::sync::Arc<dyn Context>,
}

/// A host used by a conversation. Requests may block and run on a worker.
/// Tool discovery must never launch a process and message delivery must be queued.
pub trait Hooks: Send + Sync {
    /// A quick check before building a payload. Return true if the answer is uncertain.
    fn interested(&self, _hook: Hook) -> bool {
        true
    }

    fn tools(&self, session: Audience, pack: &PackInfo) -> Vec<ToolDecl>;
    fn prompt_lines(&self, text: &str, context: &dyn Context) -> Vec<String>;
    fn tool_result(
        &self,
        tool: &str,
        arguments: &str,
        output: String,
        context: &dyn Context,
    ) -> String;
    /// Check the session's audience again at dispatch, even for a previously listed tool.
    fn call_tool(
        &self,
        session: Audience,
        name: &str,
        arguments: &str,
        context: &dyn Context,
    ) -> Result<String, ToolError>;

    fn notify(&self, event: Notification);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_session_audiences_are_disjoint() {
        for session in [Audience::Host, Audience::Persons] {
            assert!(Audience::All.includes(session));
            assert!(session.includes(session));
        }
        assert!(!Audience::Host.includes(Audience::Persons));
        assert!(!Audience::Persons.includes(Audience::Host));
    }

    #[test]
    fn clips_by_unicode_character() {
        assert_eq!(clip("\u{4f60}\u{597d}!", 2), "\u{4f60}\u{597d}");
        assert_eq!(clip("abc", 0), "");
    }
}
