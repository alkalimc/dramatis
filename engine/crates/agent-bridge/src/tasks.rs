//! The registry holds exactly one entry per running task. Completion is observed
//! through the join handle, after all channel guards and captured values drop.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use api::types::ChannelId;
use tokio::sync::watch;
use tokio::task::{AbortHandle, Id};

struct Task {
    handle: AbortHandle,
    channel: Option<ChannelId>,
}

#[derive(Clone)]
pub(crate) struct Tasks {
    live: Arc<Mutex<HashMap<Id, Task>>>,
    changed: watch::Sender<()>,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            live: Arc::default(),
            changed: watch::channel(()).0,
        }
    }
}

impl Tasks {
    pub fn spawn(
        &self,
        channel: Option<&ChannelId>,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let handle = tokio::spawn(work);
        let id = handle.id();
        live.insert(
            id,
            Task {
                handle: handle.abort_handle(),
                channel: channel.cloned(),
            },
        );
        drop(live);
        let tasks = self.clone();
        tokio::spawn(async move {
            let result = handle.await;
            tasks
                .live
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            tasks.changed.send_replace(());
            if let Err(err) = result
                && err.is_panic()
            {
                std::panic::resume_unwind(err.into_panic());
            }
        });
    }

    pub fn empty(&self) -> bool {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub async fn idle(&self) {
        let mut changes = self.changed.subscribe();
        while !self.empty() {
            let _ = changes.changed().await;
        }
    }

    pub fn cancel(&self) {
        for task in self.live.lock().unwrap_or_else(|e| e.into_inner()).values() {
            task.handle.abort();
        }
    }

    pub async fn cancel_channel(&self, channel: &ChannelId) -> bool {
        let mut changes = self.changed.subscribe();
        let ids: Vec<_> = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, task)| task.channel.as_ref() == Some(channel))
            .map(|(id, task)| {
                task.handle.abort();
                *id
            })
            .collect();
        if ids.is_empty() {
            return false;
        }
        loop {
            {
                let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
                if ids.iter().all(|id| !live.contains_key(id)) {
                    return true;
                }
            }
            let _ = changes.changed().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_releases_only_the_selected_channel_even_before_first_poll() {
        let tasks = Tasks::default();
        let one = ChannelId::from("1");
        let two = ChannelId::from("2");
        let token = Arc::new(());
        let guard = token.clone();
        tasks.spawn(Some(&one), async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        tasks.spawn(Some(&two), std::future::pending());
        assert!(tasks.cancel_channel(&one).await);
        assert_eq!(Arc::strong_count(&token), 1);
        assert!(!tasks.cancel_channel(&one).await);
        assert!(!tasks.empty());
        tasks.cancel();
        tasks.idle().await;
        assert!(tasks.empty());
    }
}
