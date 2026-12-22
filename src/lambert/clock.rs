//! Time source. Dates in nodes are Chicago dates (America/Chicago).

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::America::Chicago;

/// A source of "now", injectable for tests.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A clock stuck at one instant.
#[derive(Debug, Clone, Copy)]
pub struct FixedClock(pub DateTime<Utc>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// The calendar date in Chicago at `now`.
pub fn today_central(now: DateTime<Utc>) -> NaiveDate {
    now.with_timezone(&Chicago).date_naive()
}

/// `now` as RFC 3339 with the Chicago offset (seconds precision).
pub fn rfc3339_central(now: DateTime<Utc>) -> String {
    now.with_timezone(&Chicago)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Alias used by callers that name the operation after its output.
pub fn now_central_rfc3339(clock: &dyn Clock) -> String {
    rfc3339_central(clock.now())
}
