//! The primary's manual states, offered to one personal satellite's uplink.
//!
//! A `Home` queue handle publishes its set on a watch channel each time it
//! changes ([`HiddenStoreHandle::subscribe_sync`]).  A [`HiddenSyncFeed`] is
//! one uplink connection's end of it: the whole set on admission, then again
//! after a change, never more than once per [`COALESCE`].  Only a **personal**
//! satellite gets a feed; [`down_allowed`] is the check the write path makes
//! again for every frame, so a work satellite is never sent a state.
//!
//! [`HiddenStoreHandle::subscribe_sync`]:
//!     crate::data::perri_curation::handle::HiddenStoreHandle::subscribe_sync

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::data::perri_curation::handle::HiddenSync;
use crate::ipc::devices::Egress;
use crate::ipc::protocol::{ServerMsg, MAX_HIDDEN_SYNC_ENTRIES};

/// Publishes to one satellite are at most this often.
pub const COALESCE: Duration = Duration::from_millis(500);

/// How often a connection whose daemon has no queue handle yet looks again.
const ATTACH_RETRY: Duration = Duration::from_secs(1);

/// May `msg` be written to a satellite of this egress?  A `PerriHiddenSync`
/// goes to a personal satellite and to no other.
pub fn down_allowed(egress: Option<Egress>, msg: &ServerMsg) -> bool {
    !matches!(msg, ServerMsg::PerriHiddenSync { .. }) || egress == Some(Egress::Personal)
}

/// The `PerriHiddenSync` for a set, capped at the wire's limit.
pub fn sync_frame(sync: &HiddenSync) -> ServerMsg {
    ServerMsg::PerriHiddenSync {
        store_revision: sync.store_revision,
        entries: sync
            .entries
            .iter()
            .take(MAX_HIDDEN_SYNC_ENTRIES)
            .cloned()
            .collect(),
    }
}

/// One satellite connection's stream of [`ServerMsg::PerriHiddenSync`] frames.
#[derive(Default)]
pub struct HiddenSyncFeed {
    rx: Option<watch::Receiver<HiddenSync>>,
    /// The set has not been sent since it last changed (or since attaching).
    dirty: bool,
    last_sent: Option<Instant>,
}

impl HiddenSyncFeed {
    pub fn new() -> Self {
        Self::default()
    }

    /// The next frame to send: the set on admission, then after each change,
    /// coalesced.  `acquire` finds the daemon's queue feed; it is tried again
    /// until it has one (the queue may start after the satellite connects).
    /// Cancel-safe: dropping the future loses nothing.
    pub async fn next(
        &mut self,
        acquire: impl Fn() -> Option<watch::Receiver<HiddenSync>>,
    ) -> ServerMsg {
        loop {
            let Some(rx) = self.rx.as_mut() else {
                match acquire() {
                    Some(rx) => {
                        self.rx = Some(rx);
                        self.dirty = true;
                    }
                    None => tokio::time::sleep(ATTACH_RETRY).await,
                }
                continue;
            };
            if !self.dirty {
                if rx.changed().await.is_err() {
                    // The queue went away; look for it again.
                    self.rx = None;
                    continue;
                }
                self.dirty = true;
            }
            // Nothing is sent until the primary's queue has published once.
            if !rx.borrow().published {
                self.dirty = false;
                continue;
            }
            if let Some(last) = self.last_sent {
                tokio::time::sleep_until(last + COALESCE).await;
            }
            let frame = sync_frame(&rx.borrow_and_update());
            self.last_sent = Some(Instant::now());
            self.dirty = false;
            return frame;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn sync(revision: u64) -> HiddenSync {
        HiddenSync {
            store_revision: revision,
            entries: Arc::new(Vec::new()),
            published: true,
        }
    }

    /// What a primary's handle offers before its run loop has published.
    fn unpublished() -> HiddenSync {
        HiddenSync {
            store_revision: 0,
            entries: Arc::new(Vec::new()),
            published: false,
        }
    }

    fn revision_of(msg: &ServerMsg) -> u64 {
        match msg {
            ServerMsg::PerriHiddenSync { store_revision, .. } => *store_revision,
            other => panic!("not a sync frame: {other:?}"),
        }
    }

    #[test]
    fn only_a_personal_satellite_is_sent_a_sync() {
        let frame = sync_frame(&sync(1));
        assert!(down_allowed(Some(Egress::Personal), &frame));
        assert!(!down_allowed(Some(Egress::Work), &frame));
        assert!(!down_allowed(None, &frame));
        assert!(down_allowed(
            Some(Egress::Work),
            &ServerMsg::DaemonReconnected
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn the_set_is_sent_on_attach_then_at_most_once_per_500_ms() {
        let (tx, rx) = watch::channel(sync(1));
        let mut feed = HiddenSyncFeed::new();
        let acquire = move || Some(rx.clone());

        // On admission: at once.
        let first = feed.next(&acquire).await;
        assert_eq!(revision_of(&first), 1);
        let sent_at = Instant::now();

        // Three changes inside the window make one frame, with the last set,
        // sent no sooner than 500 ms after the previous one.
        tx.send_replace(sync(2));
        tx.send_replace(sync(3));
        tx.send_replace(sync(4));
        let second = feed.next(&acquire).await;
        assert_eq!(revision_of(&second), 4);
        assert!(Instant::now() - sent_at >= COALESCE);

        // Nothing changed: nothing is sent.
        let quiet = tokio::time::timeout(Duration::from_secs(60), feed.next(&acquire)).await;
        assert!(quiet.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_until_the_primarys_queue_has_published_then_the_first_real_set_goes_at_once(
    ) {
        let (tx, rx) = watch::channel(unpublished());
        let mut feed = HiddenSyncFeed::new();
        let acquire = move || Some(rx.clone());

        // A satellite is admitted before the queue has loaded: no frame, so
        // it cannot take an empty placeholder for the operator's set.
        let quiet = tokio::time::timeout(Duration::from_secs(60), feed.next(&acquire)).await;
        assert!(quiet.is_err(), "nothing yet");

        // Still nothing while the value moves but is not real.
        tx.send_replace(unpublished());
        let quiet = tokio::time::timeout(Duration::from_secs(60), feed.next(&acquire)).await;
        assert!(quiet.is_err(), "nothing yet");

        // The first publish is sent, even when the set is empty, with no
        // wait for the coalescing window.
        let published_at = Instant::now();
        tx.send_replace(sync(5));
        let first = feed.next(&acquire).await;
        assert_eq!(revision_of(&first), 5);
        assert_eq!(Instant::now() - published_at, Duration::ZERO);
    }
}
