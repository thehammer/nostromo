//! A daemon-internal stream of closed facts about what the Slack source saw:
//! "something arrived in a conversation, of this kind, at this timestamp".
//!
//! A later lane (replies reaching sessions through the event plane) can adapt
//! this; nothing consumes it yet. A fact carries NO text, name, channel name,
//! user id or file: only an opaque conversation reference, a kind and the Slack
//! timestamp string. It is not serialisable, its `Debug` prints neither the
//! reference nor the timestamp, and it is never stored, logged or sent on a
//! wire. The channel is bounded: a slow or absent consumer never blocks the
//! source and never grows memory (a lagging receiver drops the oldest facts).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};

use tokio::sync::broadcast;

use super::model::Ts;

/// Facts held for a slow receiver before the oldest are dropped.
pub const FACT_CAPACITY: usize = 64;

/// An opaque stand-in for a conversation, derived inside the daemon with a
/// per-process random key: equal for the same conversation within a run, never
/// a Slack id.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConversationRef(u64);

impl std::fmt::Debug for ConversationRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConversationRef(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactKind {
    Dm,
    Mention,
    ThreadReply,
    ChannelMessage,
}

/// One closed fact. Exactly these three fields.
#[derive(Clone, PartialEq, Eq)]
pub struct SlackFact {
    pub conversation_ref: ConversationRef,
    pub kind: FactKind,
    /// The Slack timestamp string of the message.
    pub ts: String,
}

impl std::fmt::Debug for SlackFact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackFact")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The publisher half. Cheap to clone; sending with no receiver does nothing
/// beyond the `receiver_count` check.
#[derive(Clone)]
pub struct FactBus {
    tx: broadcast::Sender<SlackFact>,
    key: RandomState,
}

impl Default for FactBus {
    fn default() -> Self {
        Self::new()
    }
}

impl FactBus {
    pub fn new() -> Self {
        Self::with_capacity(FACT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
            key: RandomState::new(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SlackFact> {
        self.tx.subscribe()
    }

    pub fn conversation_ref(&self, conversation: &str) -> ConversationRef {
        let mut h = self.key.build_hasher();
        conversation.hash(&mut h);
        ConversationRef(h.finish())
    }

    pub fn publish(&self, conversation: &str, kind: FactKind, ts: Ts) {
        if self.tx.receiver_count() == 0 {
            return;
        }
        let _ = self.tx.send(SlackFact {
            conversation_ref: self.conversation_ref(conversation),
            kind,
            ts: ts.to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_receiver_publish_does_nothing() {
        let bus = FactBus::new();
        bus.publish("C1", FactKind::Dm, Ts::from_secs(1));
        assert_eq!(bus.tx.receiver_count(), 0);
    }

    #[test]
    fn a_fact_has_exactly_three_fields_and_prints_no_reference() {
        // Compile-time shape: adding or removing a field breaks this pattern.
        let bus = FactBus::new();
        let SlackFact {
            conversation_ref,
            kind,
            ts,
        } = SlackFact {
            conversation_ref: bus.conversation_ref("C-SECRET"),
            kind: FactKind::Mention,
            ts: "1.000000".into(),
        };
        let _ = (conversation_ref, kind, ts);
        let fact = SlackFact {
            conversation_ref,
            kind,
            ts: "9.000000".into(),
        };
        let shown = format!("{fact:?} {:?}", fact.conversation_ref);
        assert!(!shown.contains("SECRET") && !shown.contains("9.000000"), "{shown}");
    }

    #[test]
    fn the_reference_is_stable_within_a_bus_and_hides_the_id() {
        let bus = FactBus::new();
        assert_eq!(bus.conversation_ref("C1"), bus.conversation_ref("C1"));
        assert_ne!(bus.conversation_ref("C1"), bus.conversation_ref("C2"));
    }

    #[tokio::test]
    async fn a_lagging_receiver_drops_and_never_blocks() {
        let bus = FactBus::with_capacity(4);
        let mut rx = bus.subscribe();
        for n in 0..20 {
            bus.publish("C1", FactKind::ChannelMessage, Ts::from_secs(n));
        }
        assert!(matches!(
            rx.recv().await,
            Err(broadcast::error::RecvError::Lagged(_))
        ));
        assert!(rx.recv().await.is_ok());
    }
}
