//! A channel lock is kept alive by its holder and queued waiters. The registry
//! is held only for lookup and nonblocking probes, never across an await.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::Mutex as AsyncMutex;
use world::ChannelId;

#[derive(Default)]
pub(crate) struct ChannelLocks(Mutex<HashMap<ChannelId, Weak<AsyncMutex<()>>>>);

impl ChannelLocks {
    pub(crate) fn get(&self, ch: ChannelId) -> Arc<AsyncMutex<()>> {
        let mut locks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = locks.get(&ch).and_then(Weak::upgrade) {
            return lock;
        }
        // A terminal may never tick. Reclaim idle slots before growing the map.
        if locks.len() == locks.capacity() {
            locks.retain(|_, lock| lock.strong_count() != 0);
        }
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(ch, Arc::downgrade(&lock));
        lock
    }

    /// Snapshot for idle expiry. A caller may be holding the world mutex, so
    /// never wait for a channel here.
    pub(crate) fn busy(&self) -> Vec<ChannelId> {
        let mut locks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut busy = Vec::new();
        locks.retain(|&ch, weak| {
            let Some(lock) = weak.upgrade() else {
                return false;
            };
            if lock.try_lock().is_err() {
                busy.push(ch);
            }
            true
        });
        busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_preserves_queued_turns_and_their_order() {
        let locks = ChannelLocks::default();
        let ch = ChannelId(1);
        let first = locks.get(ch).lock_owned().await;
        let mut next = Box::pin(locks.get(ch).lock_owned());
        let mut later = Box::pin(locks.get(ch).lock_owned());
        assert!(futures::poll!(&mut next).is_pending());
        assert!(futures::poll!(&mut later).is_pending());

        for n in 2..200 {
            drop(locks.get(ChannelId(n)).try_lock_owned().unwrap());
        }
        assert!(locks.0.lock().unwrap().len() < 10);
        assert_eq!(locks.busy(), [ch]);
        assert!(locks.get(ch).try_lock_owned().is_err());

        drop(first);
        assert!(futures::poll!(&mut later).is_pending());
        let second = next.await;
        assert!(locks.get(ch).try_lock_owned().is_err());
        drop(second);
        drop(later.await);
        assert!(locks.busy().is_empty());
        assert!(locks.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancellation_releases_the_last_waiter() {
        let locks = ChannelLocks::default();
        let ch = ChannelId(1);
        let held = locks.get(ch).lock_owned().await;
        let mut waiting = Box::pin(locks.get(ch).lock_owned());
        assert!(futures::poll!(&mut waiting).is_pending());
        drop(held);
        drop(waiting);
        assert!(locks.busy().is_empty());
        assert!(locks.0.lock().unwrap().is_empty());
        assert!(locks.get(ch).try_lock_owned().is_ok());
    }
}
