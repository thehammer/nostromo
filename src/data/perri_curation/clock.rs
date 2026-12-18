//! The clock the manual states run on: the instant, and the zone a bare date
//! (`YYYY-MM-DD`) is read in.
//!
//! Injected everywhere: production uses [`SystemClock`]; tests use
//! [`FixedClock`] and never read the machine's zone or hour.

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

pub trait QueueClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    fn zone(&self) -> Tz;
}

/// The wall clock and this machine's zone (`TZ`, else `/etc/localtime`, else
/// UTC), read once when built.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    zone: Tz,
}

impl SystemClock {
    pub fn new() -> Self {
        SystemClock {
            zone: system_zone(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn zone(&self) -> Tz {
        self.zone
    }
}

fn system_zone() -> Tz {
    if let Some(tz) = std::env::var("TZ")
        .ok()
        .and_then(|v| v.trim_start_matches(':').parse::<Tz>().ok())
    {
        return tz;
    }
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| {
            let s = target.to_string_lossy().into_owned();
            let (_, name) = s.split_once("zoneinfo/")?;
            name.parse::<Tz>().ok()
        })
        .unwrap_or(Tz::UTC)
}

/// A clock that says what it is told: for tests.
#[derive(Debug)]
pub struct FixedClock {
    now: Mutex<DateTime<Utc>>,
    zone: Tz,
}

impl FixedClock {
    pub fn new(now: DateTime<Utc>, zone: Tz) -> Self {
        FixedClock {
            now: Mutex::new(now),
            zone,
        }
    }

    pub fn set(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    pub fn advance(&self, by: chrono::Duration) {
        let mut now = self.now.lock().unwrap();
        *now += by;
    }
}

impl QueueClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    fn zone(&self) -> Tz {
        self.zone
    }
}
