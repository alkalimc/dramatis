//! One FIFO at each boundary. A burst of disposable text must leave space
//! for the final message, terminal activity and synchronous requests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, SyncSender, TrySendError};

pub(crate) struct Sender<T> {
    tx: SyncSender<(T, bool)>,
    pending: Arc<AtomicUsize>,
    delta_limit: usize,
}

pub(crate) fn bounded<T>(capacity: usize) -> (Sender<T>, impl Iterator<Item = T>) {
    let (tx, rx) = mpsc::sync_channel::<(T, bool)>(capacity);
    let pending = Arc::new(AtomicUsize::new(0));
    let sender = Sender {
        tx,
        pending: pending.clone(),
        delta_limit: capacity * 3 / 4,
    };
    let items = rx.into_iter().map(move |(item, delta)| {
        if delta {
            pending.fetch_sub(1, Relaxed);
        }
        item
    });
    (sender, items)
}

impl<T> Sender<T> {
    pub fn send(&self, item: T, delta: bool) -> Result<(), TrySendError<()>> {
        if delta && self.pending.fetch_add(1, Relaxed) >= self.delta_limit {
            self.pending.fetch_sub(1, Relaxed);
            return Ok(());
        }
        self.tx.try_send((item, delta)).or_else(|e| {
            if delta {
                self.pending.fetch_sub(1, Relaxed);
            }
            match e {
                TrySendError::Full(_) if delta => Ok(()),
                TrySendError::Full(_) => Err(TrySendError::Full(())),
                TrySendError::Disconnected(_) => Err(TrySendError::Disconnected(())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_leaves_room_and_keeps_order() {
        let (tx, mut rx) = bounded(4);
        for i in 1..=50 {
            tx.send(i, true).unwrap();
        }
        tx.send(51, false).unwrap();
        assert_eq!(tx.send(52, false), Err(TrySendError::Full(())));
        assert_eq!(rx.next(), Some(1));
        tx.send(53, true).unwrap();
        drop(tx);
        assert_eq!(rx.collect::<Vec<_>>(), [2, 3, 51, 53]);
    }
}
