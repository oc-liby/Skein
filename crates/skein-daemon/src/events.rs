//! In-process event fan-out to authenticated IPC subscribers.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use skein_core::EventPublisher;
use skein_types::{EventEnvelope, SubscriptionId, events::any_topic_matches};
use tokio::sync::broadcast;

const EVENT_BUS_CAPACITY: usize = 2048;
const EPHEMERAL_SEQ_BASE: u64 = 1 << 63;

#[derive(Clone)]
pub struct EventBus {
    sender: broadcast::Sender<EventEnvelope>,
    next_ephemeral: std::sync::Arc<AtomicU64>,
}

impl EventBus {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        Self {
            sender,
            next_ephemeral: std::sync::Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        self.sender.subscribe()
    }

    pub fn publish(&self, event: EventEnvelope) {
        let _ = self.sender.send(event);
    }

    pub fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }

    pub fn next_ephemeral_seq(&self) -> u64 {
        let counter = self.next_ephemeral.fetch_add(1, Ordering::Relaxed);
        EPHEMERAL_SEQ_BASE | (counter & !EPHEMERAL_SEQ_BASE)
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventPublisher for EventBus {
    fn publish(&self, event: EventEnvelope) {
        let _ = self.sender.send(event);
    }
}

#[derive(Debug, Clone)]
pub struct ActiveSubscription {
    pub id: SubscriptionId,
    pub topics: Vec<String>,
}

/// Per-connection subscription state. Empty topics means all topics; trailing
/// `*` acts as a prefix wildcard.
#[derive(Debug, Default)]
pub struct SubscriptionState {
    inner: Mutex<Option<ActiveSubscription>>,
}

impl SubscriptionState {
    pub fn subscribe(&self, topics: Vec<String>) -> SubscriptionId {
        let id = SubscriptionId::new();
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(ActiveSubscription {
                id: id.clone(),
                topics,
            });
        }
        id
    }

    pub fn unsubscribe(&self) -> bool {
        self.inner
            .lock()
            .map(|mut guard| guard.take().is_some())
            .unwrap_or(false)
    }

    pub fn active_id(&self) -> Option<SubscriptionId> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|sub| sub.id.clone()))
    }

    pub fn matches(&self, topic: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(|sub| any_topic_matches(&sub.topics, topic))
            })
            .unwrap_or(false)
    }
}
