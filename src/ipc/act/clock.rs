//! The clock the Act checks read. In production it is the machine's own; a
//! test moves it forward (`advance`) to show expiry and the rolling hour
//! without waiting. Only ever forward: a check can be made to see a later
//! time, never an earlier one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct ActClock {
    ahead_ms: AtomicU64,
    /// The wall clock and the monotonic clock as first read together: what
    /// [`Self::steady_wall_ms`] counts from.
    anchor: OnceLock<(Instant, u64)>,
}

impl ActClock {
    /// Wall-clock milliseconds since the epoch.
    pub fn wall_ms(&self) -> u64 {
        chrono::Utc::now().timestamp_millis().max(0) as u64 + self.ahead_ms.load(Ordering::SeqCst)
    }

    /// A wall-clock reading that only moves with the monotonic clock: the wall
    /// time at the first call plus the time elapsed since by `mono`, so a step
    /// of the system clock (a sync, a change of zone) moves none of what is
    /// stamped with it. Compared with a phone's signed time, it says when
    /// something happened *here* on the same scale, however the clock moved.
    pub fn steady_wall_ms(&self) -> u64 {
        let (at, wall_ms) = self.anchor.get_or_init(|| (self.mono(), self.wall_ms()));
        wall_ms + self.mono().saturating_duration_since(*at).as_millis() as u64
    }

    /// Wall-clock time as a timestamp.
    pub fn now_utc(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
            + chrono::Duration::milliseconds(self.ahead_ms.load(Ordering::SeqCst) as i64)
    }

    /// The monotonic clock (rate limits, how long ids are remembered).
    pub fn mono(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.ahead_ms.load(Ordering::SeqCst))
    }

    /// Move this clock forward by `by` (tests).
    pub fn advance(&self, by: Duration) {
        self.ahead_ms
            .fetch_add(by.as_millis() as u64, Ordering::SeqCst);
    }
}
