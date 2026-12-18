//! Per-method rate limiting for the Slack client: a sliding one-minute window
//! at a budget below Slack's floor, plus a block that honours `Retry-After`.
//!
//! Time comes from an injectable [`Clock`] so tests never wait.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};

use super::client::SlackMethod;
use super::error::SlackError;

const WINDOW_MS: u64 = 60_000;
/// Block length when Slack gives no usable `Retry-After`.
pub const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(30);
/// Longest block we accept from a `Retry-After`.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(15 * 60);

/// Time source. `System` is the real clock; `Manual` only moves when told to
/// (and a `Manual` sleep jumps the clock forward at once), so limiter tests
/// are instant and exact.
#[derive(Debug, Clone)]
pub struct Clock {
    kind: ClockKind,
    base_utc: DateTime<Utc>,
}

#[derive(Debug, Clone)]
enum ClockKind {
    System(std::time::Instant),
    Manual(Arc<AtomicU64>),
}

impl Clock {
    pub fn system() -> Self {
        Self {
            kind: ClockKind::System(std::time::Instant::now()),
            base_utc: Utc::now(),
        }
    }

    pub fn manual() -> Self {
        Self {
            kind: ClockKind::Manual(Arc::new(AtomicU64::new(0))),
            base_utc: Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap(),
        }
    }

    /// Move a manual clock forward. No effect on the system clock.
    pub fn advance(&self, by: Duration) {
        if let ClockKind::Manual(ms) = &self.kind {
            ms.fetch_add(by.as_millis() as u64, Ordering::SeqCst);
        }
    }

    /// Milliseconds since this clock started (monotonic).
    pub fn now_ms(&self) -> u64 {
        match &self.kind {
            ClockKind::System(start) => start.elapsed().as_millis() as u64,
            ClockKind::Manual(ms) => ms.load(Ordering::SeqCst),
        }
    }

    pub fn to_utc(&self, ms: u64) -> DateTime<Utc> {
        self.base_utc + chrono::Duration::milliseconds(ms as i64)
    }

    /// A test clock that only moves when told to.
    pub fn is_manual(&self) -> bool {
        matches!(self.kind, ClockKind::Manual(_))
    }

    pub async fn sleep(&self, d: Duration) {
        match &self.kind {
            ClockKind::System(_) => tokio::time::sleep(d).await,
            ClockKind::Manual(_) => self.advance(d),
        }
    }
}

/// Parse a `Retry-After` header (whole seconds). Missing or garbage → 30 s;
/// anything is capped at 15 minutes.
pub fn retry_after_or_default(header: Option<&str>) -> Duration {
    header
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_RETRY_AFTER)
        .min(MAX_RETRY_AFTER)
}

#[derive(Default)]
struct MethodState {
    sent: VecDeque<u64>,
    blocked_until: Option<u64>,
    total: usize,
}

pub struct Limiter {
    clock: Clock,
    max_wait: Duration,
    state: Mutex<HashMap<SlackMethod, MethodState>>,
}

impl Limiter {
    /// `max_wait`: the longest a call may wait for budget before it gets
    /// `SlackError::Budget` instead (production: 60 s).
    pub fn new(clock: Clock, max_wait: Duration) -> Self {
        Self {
            clock,
            max_wait,
            state: Mutex::new(HashMap::new()),
        }
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// Admit one request for `m`, waiting for budget if that is short enough.
    /// The admitted request is counted.
    pub async fn acquire(&self, m: SlackMethod) -> Result<(), SlackError> {
        let mut waited = Duration::ZERO;
        loop {
            let wait_ms = {
                let mut all = self.state.lock().unwrap();
                let st = all.entry(m).or_default();
                let now = self.clock.now_ms();
                if let Some(until) = st.blocked_until {
                    if until > now {
                        return Err(SlackError::RateLimited {
                            until: self.clock.to_utc(until),
                            retry_in: Duration::from_millis(until - now),
                        });
                    }
                    st.blocked_until = None;
                }
                while st.sent.front().is_some_and(|t| now >= t + WINDOW_MS) {
                    st.sent.pop_front();
                }
                if st.sent.len() < m.budget_per_minute() {
                    st.sent.push_back(now);
                    st.total += 1;
                    return Ok(());
                }
                st.sent.front().map(|t| t + WINDOW_MS - now).unwrap_or(0)
            };
            let wait = Duration::from_millis(wait_ms.max(1));
            // One call never waits more than `max_wait` in total, however
            // many times the window slides under it.
            if waited + wait > self.max_wait {
                return Err(SlackError::Budget { retry_in: wait });
            }
            self.clock.sleep(wait).await;
            waited += wait;
        }
    }

    /// Slack said to back off: block `m` for `retry_after`.
    pub fn block(&self, m: SlackMethod, retry_after: Duration) -> DateTime<Utc> {
        let until = self.clock.now_ms() + retry_after.as_millis() as u64;
        let mut all = self.state.lock().unwrap();
        let st = all.entry(m).or_default();
        st.blocked_until = Some(st.blocked_until.map_or(until, |u| u.max(until)));
        self.clock.to_utc(until)
    }

    /// When `m` is blocked until, if it still is (the source's "Paused by
    /// Slack until").
    pub fn blocked_until(&self, m: SlackMethod) -> Option<DateTime<Utc>> {
        let all = self.state.lock().unwrap();
        let until = all.get(&m)?.blocked_until?;
        (until > self.clock.now_ms()).then(|| self.clock.to_utc(until))
    }

    /// Requests admitted so far, per method.
    pub fn requests_by_method(&self) -> HashMap<SlackMethod, usize> {
        let all = self.state.lock().unwrap();
        all.iter().map(|(m, s)| (*m, s.total)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter(max_wait_s: u64) -> (Limiter, Clock) {
        let clock = Clock::manual();
        (
            Limiter::new(clock.clone(), Duration::from_secs(max_wait_s)),
            clock,
        )
    }

    #[tokio::test]
    async fn spends_the_budget_then_waits_for_the_window() {
        let (l, clock) = limiter(60);
        for _ in 0..45 {
            l.acquire(SlackMethod::ConversationsInfo).await.unwrap();
        }
        assert_eq!(clock.now_ms(), 0, "within budget nothing waits");
        l.acquire(SlackMethod::ConversationsInfo).await.unwrap();
        assert_eq!(
            clock.now_ms(),
            60_000,
            "the 46th waits for the first to age out"
        );
        assert_eq!(l.requests_by_method()[&SlackMethod::ConversationsInfo], 46);
    }

    #[tokio::test]
    async fn too_long_a_wait_is_a_budget_error() {
        let (l, _clock) = limiter(5);
        for _ in 0..45 {
            l.acquire(SlackMethod::ConversationsInfo).await.unwrap();
        }
        let err = l.acquire(SlackMethod::ConversationsInfo).await.unwrap_err();
        assert!(
            matches!(err, SlackError::Budget { retry_in } if retry_in == Duration::from_secs(60))
        );
        assert_eq!(l.requests_by_method()[&SlackMethod::ConversationsInfo], 45);
    }

    #[tokio::test]
    async fn budgets_are_per_method() {
        let (l, _c) = limiter(5);
        l.acquire(SlackMethod::AppsConnectionsOpen).await.unwrap(); // Tier 1: 1/min
        assert!(l.acquire(SlackMethod::AppsConnectionsOpen).await.is_err());
        l.acquire(SlackMethod::ConversationsInfo).await.unwrap();
    }

    #[tokio::test]
    async fn a_block_refuses_without_counting_then_lifts() {
        let (l, clock) = limiter(60);
        let m = SlackMethod::ConversationsHistory;
        l.block(m, Duration::from_secs(7));
        assert!(l.blocked_until(m).is_some());
        assert!(matches!(
            l.acquire(m).await,
            Err(SlackError::RateLimited { .. })
        ));
        assert_eq!(l.requests_by_method().get(&m).copied().unwrap_or(0), 0);
        clock.advance(Duration::from_secs(7));
        assert!(l.blocked_until(m).is_none());
        l.acquire(m).await.unwrap();
    }

    #[test]
    fn retry_after_parsing() {
        assert_eq!(retry_after_or_default(Some("7")), Duration::from_secs(7));
        assert_eq!(retry_after_or_default(Some("soon")), DEFAULT_RETRY_AFTER);
        assert_eq!(retry_after_or_default(None), DEFAULT_RETRY_AFTER);
        assert_eq!(retry_after_or_default(Some("99999")), MAX_RETRY_AFTER);
    }
}
