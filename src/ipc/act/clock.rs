//! The clock the Act checks read. In production it is the machine's own; a
//! test moves it forward (`advance`) to show expiry and the rolling hour
//! without waiting. Only ever forward: a check can be made to see a later
//! time, never an earlier one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct ActClock {
    ahead_ms: AtomicU64,
}

impl ActClock {
    /// Wall-clock milliseconds since the epoch.
    pub fn wall_ms(&self) -> u64 {
        chrono::Utc::now().timestamp_millis().max(0) as u64 + self.ahead_ms.load(Ordering::SeqCst)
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
