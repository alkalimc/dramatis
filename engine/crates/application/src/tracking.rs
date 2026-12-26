//! Track events across the application and agent so external writes are announced once.
use std::collections::BTreeMap;
use std::sync::Mutex;

use api::port::{Event, Sink};
use projection::convert;
use world::{ChannelId, MessageId};

/// The newest announcements in the current save. Message ids increase across
/// channels, and become available again on rewind or removal.
#[derive(Debug, Default)]
pub struct Seen(Mutex<History>);

#[derive(Debug, Default)]
struct History {
    ids: BTreeMap<MessageId, ChannelId>,
    /// The last id before the earliest cut since the previous poll.
    rewound: Option<i64>,
}

impl Seen {
    const KEEP: usize = 1024;

    fn state(&self) -> std::sync::MutexGuard<'_, History> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record(&self, event: &Event) {
        // Text deltas, activity and other high-frequency events need no lock.
        let (channel, id) = match event {
            Event::MessageAdded(e) => (&e.message.channel, &e.message.id),
            Event::Rewound(e) => (&e.channel, &e.from),
            Event::MessageRemoved(e) => (&e.channel, &e.message),
            _ => return,
        };
        let (Ok(channel), Ok(id)) = (convert::world_channel(channel), convert::world_message(id))
        else {
            return;
        };
        let mut state = self.state();
        if matches!(event, Event::MessageAdded(_)) {
            state.ids.insert(id, channel);
            if state.ids.len() > Self::KEEP {
                state.ids.pop_first();
            }
            return;
        }
        let floor = id.0.saturating_sub(1);
        state.rewound = Some(state.rewound.map_or(floor, |old| old.min(floor)));
        if matches!(event, Event::Rewound(_)) {
            state.ids.retain(|key, ch| *ch != channel || *key < id);
        } else if state.ids.get(&id) == Some(&channel) {
            state.ids.remove(&id);
        }
    }

    /// Replacing the connection invalidates both ids and any pending cut.
    pub(crate) fn reset(&self) {
        *self.state() = History::default();
    }

    /// Another process freed the ids above this one.
    pub fn forget_above(&self, newest: i64) {
        let mut state = self.state();
        while state
            .ids
            .last_key_value()
            .is_some_and(|(id, _)| id.0 > newest)
        {
            state.ids.pop_last();
        }
    }

    pub fn take_rewound(&self) -> Option<i64> {
        self.state().rewound.take()
    }

    pub fn has(&self, id: &str) -> bool {
        id.parse()
            .is_ok_and(|id| self.state().ids.contains_key(&MessageId(id)))
    }

    pub(crate) fn announced(&self, id: MessageId, channel: ChannelId) -> bool {
        self.state().ids.get(&id) == Some(&channel)
    }
}

/// A sink that notes what it forwards in a [`Seen`].
pub struct Tracking {
    pub inner: std::sync::Arc<dyn Sink>,
    pub seen: std::sync::Arc<Seen>,
}

impl Sink for Tracking {
    fn emit(&self, event: Event) {
        self.seen.record(&event);
        self.inner.emit(event);
    }
}
