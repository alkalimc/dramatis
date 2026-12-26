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
    ids: BTreeMap<MessageId, (ChannelId, String)>,
    /// Reconcile changes made through the polling connection too.
    rewound: bool,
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
        if let Event::MessageAdded(e) = event {
            state
                .ids
                .insert(id, (channel, e.message.anchor_fingerprint.clone()));
            if state.ids.len() > Self::KEEP {
                state.ids.pop_first();
            }
            return;
        }
        state.rewound = true;
        if matches!(event, Event::Rewound(_)) {
            state.ids.retain(|key, (ch, _)| *ch != channel || *key < id);
        } else if state.ids.get(&id).is_some_and(|(ch, _)| *ch == channel) {
            state.ids.remove(&id);
        }
    }

    /// Replacing the connection invalidates both ids and any pending cut.
    pub(crate) fn reset(&self) {
        *self.state() = History::default();
    }

    /// Another process freed the ids above this one.
    pub(crate) fn forget_above(&self, newest: i64) {
        let mut state = self.state();
        while state
            .ids
            .last_key_value()
            .is_some_and(|(id, _)| id.0 > newest)
        {
            state.ids.pop_last();
        }
    }

    pub(crate) fn take_rewound(&self) -> bool {
        std::mem::take(&mut self.state().rewound)
    }

    #[cfg(test)]
    pub(crate) fn has(&self, id: &str) -> bool {
        id.parse()
            .is_ok_and(|id| self.state().ids.contains_key(&MessageId(id)))
    }

    pub(crate) fn announced(&self, row: &world::message::Message) -> bool {
        self.state()
            .ids
            .get(&row.id)
            .is_some_and(|(ch, fingerprint)| {
                *ch == row.channel && *fingerprint == world::scene::fingerprint(row)
            })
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
