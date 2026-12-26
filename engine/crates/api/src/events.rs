//! Everything the engine pushes to the UI unasked. The UI's external store is fed only by
//! these and by command results.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::types::{Author, ChannelId, FactId, MessageId, Mode, PersonId, Target};
use crate::views::{Message, QuotaStatus, ToolAction};

macro_rules! events {
    ($($(#[$doc:meta])* $name:ident $body:tt)*) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
            pub struct $name $body
        )*

        /// Event names as the UI listens for them.
        pub const EVENTS: &[&str] = &[$(stringify!($name)),*];

        /// Everything the engine can push to a sink.
        #[derive(Debug, Clone, PartialEq)]
        pub enum Event {
            $($name($name),)*
        }

        /// Pass the payload type names to a consumer macro in an adapter.
        #[macro_export]
        macro_rules! visit_events {
            ($visitor:ident) => {
                $visitor! { $($name),* }
            };
        }
    };
}

events! {
    /// A chunk of a reply being generated. `message` is stable across the stream.
    MessageDelta {
        pub channel: ChannelId,
        pub message: MessageId,
        pub author: Author,
        pub delta: String,
    }

    /// What a speaker is doing on a channel, from the moment its turn starts until the
    /// reply is complete or the turn fails. One speaker has at most one live activity per
    /// channel; a UI shows it as `<name> is typing` and clears it on `done` or `failed`.
    /// Not sent for the invisible wrap-up.
    TurnActivity {
        pub channel: ChannelId,
        pub author: Author,
        pub state: ActivityState,
    }

    /// A message is complete and stored: a finished stream, a user message echoed back,
    /// an unprompted opening, an interjection.
    MessageAdded {
        pub message: Message,
    }

    /// A tool call, shown as a visible action line under the message it belongs to.
    ToolCalled {
        pub channel: ChannelId,
        pub message: MessageId,
        pub author: Author,
        pub action: ToolAction,
    }

    /// Narrative state changed; the UI refetches what it shows of it.
    WorldChanged {
        pub changes: Vec<WorldChange>,
    }

    /// A person or group changed mode, by the user or by the host on the user's behalf.
    ModeChanged {
        pub target: Target,
        pub mode: Mode,
    }

    /// Roster grouping changed (trust or contact moved people between groups).
    RosterChanged {
        pub persons: Vec<PersonId>,
    }

    /// Away mode was turned on or off. `by_message`: the user's own message ended it.
    AwayChanged {
        pub away: bool,
        pub by_message: bool,
    }

    /// Quota use, band or release time changed.
    QuotaChanged {
        pub status: QuotaStatus,
    }

    /// The user took a message back: it and every later message of the channel are gone
    /// (and so is what the engine wrote because of them). A UI drops them from the view
    /// and refetches what it shows of the narrative state.
    Rewound {
        pub channel: ChannelId,
        pub from: MessageId,
    }

    /// The user deleted one message, or a regenerated reply replaced it: it is gone from the
    /// channel and from what the model is shown. Memories already written stay.
    MessageRemoved {
        pub channel: ChannelId,
        pub message: MessageId,
    }

    /// Shown as a system notification when the window is closed. The text is the
    /// person's own line.
    Notification {
        pub person: PersonId,
        pub channel: ChannelId,
        pub message: MessageId,
        pub text: String,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorldChange {
    Fact {
        id: FactId,
    },
    Channel {
        id: ChannelId,
    },
    Trust {
        person: PersonId,
    },
    Digest,
    /// The open save's file was changed by another process and this one stopped using it
    /// (see `AppStatus::changed_elsewhere`).
    Save,
}

/// The step a speaker's turn is in. Sent only when it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityState {
    /// A request is out and no text has come back yet: includes the wait for the first
    /// chunk, the retry after a refusal, and an endpoint's rate-limit back-off.
    Thinking,
    /// Reply text is streaming.
    Writing,
    /// A tool is running (a lookup, a colleague pulled in, a request to a person).
    Tool { name: String },
    /// The reply is complete and stored. Clears the indicator.
    Done,
    /// The turn ended without a reply (or was cancelled). Clears the indicator.
    Failed { reason: ActivityFailure },
}

/// Why a turn failed, coarse enough to pick a word and nothing more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ActivityFailure {
    RateLimited,
    QuotaExhausted,
    /// The endpoint refused a request that carried a picture: this model cannot see it.
    ImageUnsupported,
    /// The endpoint answered twice with canned boilerplate instead of a reply.
    Refused,
    /// The model call outlasted its time allowance.
    TimedOut,
    /// The future was dropped before the turn ended.
    Cancelled,
    Error,
}
