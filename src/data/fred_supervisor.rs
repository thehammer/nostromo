//! Keeps Fred's Graph poll loops alive.
//!
//! A poll loop must never park for good. Three layers, from the inside out:
//!
//! 1. every Graph request has a connect and a whole-request timeout
//!    (`graph_client`);
//! 2. every fetch iteration runs under [`within_deadline`], so a stall in any
//!    layer ends the iteration with a logged, closed-class failure;
//! 3. [`supervise_with_progress`] runs the loop as a task, records when it
//!    last completed an iteration ([`Heartbeat`]) or fetched a Graph page (its
//!    progress counter moved), and aborts and restarts a loop that has done
//!    neither in far too long, or that panicked or ended. A first mailbox sync
//!    of many pages therefore runs to the end however long it takes.
//!
//! Logging rule for this module: the fetcher's name and numbers only, never
//! response bodies, subjects, addresses or an error's text.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use tracing::warn;

/// Longest an iteration may go without a Graph page (or token) arriving before
/// it is abandoned. Graph answers a page in well under a second; a first
/// mailbox sync of thousands of messages is many pages, each of which resets
/// this deadline (see [`within_deadline`]).
pub const ITERATION_TIMEOUT: Duration = Duration::from_secs(60);

/// A loop is stalled after this many poll intervals without completing an
/// iteration (but never less than [`STALE_MIN`]).
pub const STALE_FACTOR: u32 = 5;

/// Smallest stall threshold, however short the poll interval.
pub const STALE_MIN: Duration = Duration::from_secs(120);

/// How often the watchdog looks at the loop's heartbeat.
pub const CHECK_EVERY: Duration = Duration::from_secs(15);

/// Fewest seconds between two starts of one loop (at most one restart a minute).
pub const RESTART_GAP: Duration = Duration::from_secs(60);

/// A successful fetch is logged at most this often, so the log shows when a
/// source last worked without a line every few seconds.
pub const SUCCESS_LOG_EVERY: Duration = Duration::from_secs(10 * 60);

/// Deadlines and watchdog timing of the Fred poll loops. `Default` is
/// production; tests shorten them.
#[derive(Debug, Clone)]
pub struct Supervision {
    /// See [`ITERATION_TIMEOUT`].
    pub iteration_timeout: Duration,
    /// See [`STALE_FACTOR`].
    pub stale_factor: u32,
    /// See [`STALE_MIN`].
    pub stale_min: Duration,
    /// See [`CHECK_EVERY`].
    pub check_every: Duration,
    /// See [`RESTART_GAP`].
    pub restart_gap: Duration,
    /// See [`SUCCESS_LOG_EVERY`].
    pub success_log_every: Duration,
}

impl Default for Supervision {
    fn default() -> Self {
        Self {
            iteration_timeout: ITERATION_TIMEOUT,
            stale_factor: STALE_FACTOR,
            stale_min: STALE_MIN,
            check_every: CHECK_EVERY,
            restart_gap: RESTART_GAP,
            success_log_every: SUCCESS_LOG_EVERY,
        }
    }
}

impl Supervision {
    /// How long past its expected wake-up a loop polling every `poll` may stay
    /// silent before the watchdog acts.
    pub fn stale_after(&self, poll: Duration) -> Duration {
        poll.saturating_mul(self.stale_factor).max(self.stale_min)
    }
}

// ── Heartbeat ─────────────────────────────────────────────────────────────────

/// When a poll loop last completed an iteration, and how long it then meant to
/// sleep (a throttled loop is quiet for up to 15 minutes on purpose). Uses
/// tokio's clock, so a paused test clock drives it.
#[derive(Debug, Clone)]
pub struct Heartbeat {
    inner: Arc<Mutex<Beat>>,
}

#[derive(Debug, Clone, Copy)]
struct Beat {
    at: Instant,
    pause: Duration,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self::new()
    }
}

impl Heartbeat {
    /// A heartbeat that last beat just now.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Beat {
                at: Instant::now(),
                pause: Duration::ZERO,
            })),
        }
    }

    /// An iteration completed (success or failure); the loop now sleeps for at
    /// most `pause` before the next one.
    pub fn beat(&self, pause: Duration) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = Beat {
            at: Instant::now(),
            pause,
        };
    }

    /// Time since the last completed iteration.
    pub fn age(&self) -> Duration {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .at
            .elapsed()
    }

    /// True when the loop is more than `stale_after` past the end of the sleep
    /// it announced.
    pub fn overdue(&self, stale_after: Duration) -> bool {
        let beat = *self.inner.lock().unwrap_or_else(|e| e.into_inner());
        beat.at.elapsed() > beat.pause.saturating_add(stale_after)
    }
}

// ── Iteration deadline ────────────────────────────────────────────────────────

/// The iteration made no progress for the whole deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineExceeded;

/// Run `fut`, giving up (and dropping it) when `limit` passes with no change
/// in `progress`. `progress` counts completed Graph pages, so a long first
/// sync of many pages keeps going while a stalled one ends. With a counter
/// that never moves this is a plain timeout of `limit`.
pub async fn within_deadline<F: Future>(
    limit: Duration,
    progress: &AtomicU64,
    fut: F,
) -> Result<F::Output, DeadlineExceeded> {
    let mut fut = std::pin::pin!(fut);
    let mut seen = progress.load(Ordering::Relaxed);
    loop {
        tokio::select! {
            out = &mut fut => return Ok(out),
            _ = tokio::time::sleep(limit) => {
                let now = progress.load(Ordering::Relaxed);
                if now == seen {
                    return Err(DeadlineExceeded);
                }
                seen = now;
            }
        }
    }
}

// ── Success log throttle ──────────────────────────────────────────────────────

/// Lets a message through at most once per interval.
#[derive(Debug)]
pub struct LogEvery {
    every: Duration,
    last: Option<Instant>,
}

impl LogEvery {
    pub fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    /// True when a message may be logged now (and records that it was).
    pub fn due(&mut self) -> bool {
        self.due_at(Instant::now())
    }

    fn due_at(&mut self, now: Instant) -> bool {
        match self.last {
            Some(last) if now.saturating_duration_since(last) < self.every => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

// ── Supervisor ────────────────────────────────────────────────────────────────

/// [`supervise_with_progress`] for a loop with no progress counter: only
/// completed iterations count as liveness.
pub fn supervise<F, Fut>(
    name: &'static str,
    poll: Duration,
    cfg: Supervision,
    make: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(Heartbeat) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    supervise_with_progress(name, poll, cfg, Arc::new(AtomicU64::new(0)), make)
}

/// Run the loop `make` builds as a supervised task. `make` is called once per
/// (re)start with a fresh [`Heartbeat`] that the loop must `beat` after every
/// completed iteration; a move of `progress` (the loop's own Graph pages, see
/// `GraphClient::with_own_progress`) between two checks counts as a beat too.
/// The task is aborted and started again when
///
/// * the heartbeat is overdue (`cfg.stale_after(poll)` past the pause the loop
///   announced, with no progress meanwhile): one `warn!` with the fetcher's
///   name and the age;
/// * it panics or returns: one `warn!`, no payload.
///
/// Starts are at least `cfg.restart_gap` apart. The returned handle belongs to
/// the supervisor; aborting it stops the loop too.
pub fn supervise_with_progress<F, Fut>(
    name: &'static str,
    poll: Duration,
    cfg: Supervision,
    progress: Arc<AtomicU64>,
    make: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(Heartbeat) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let stale_after = cfg.stale_after(poll);
        loop {
            let started = Instant::now();
            let heartbeat = Heartbeat::new();
            let mut seen = progress.load(Ordering::Relaxed);
            let mut task = tokio::spawn(make(heartbeat.clone()));
            let guard = AbortOnDrop(task.abort_handle());

            loop {
                tokio::select! {
                    ended = &mut task => {
                        match ended {
                            Err(e) if e.is_panic() => {
                                warn!(fetcher = name, "fred fetch loop panicked; restarting");
                            }
                            _ => warn!(fetcher = name, "fred fetch loop ended; restarting"),
                        }
                        break;
                    }
                    _ = tokio::time::sleep(cfg.check_every) => {
                        let now = progress.load(Ordering::Relaxed);
                        if now != seen {
                            // A page arrived: the loop is mid-iteration and
                            // working, however long the iteration has run.
                            seen = now;
                            heartbeat.beat(Duration::ZERO);
                        }
                        if heartbeat.overdue(stale_after) {
                            warn!(
                                fetcher = name,
                                age_secs = heartbeat.age().as_secs(),
                                "fred fetch loop completed no iteration for too long; restarting"
                            );
                            task.abort();
                            break;
                        }
                    }
                }
            }
            drop(guard);

            tokio::time::sleep_until(started + cfg.restart_gap).await;
        }
    })
}

/// Aborts the loop task when the supervisor itself is dropped or aborted.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_after_is_five_polls_with_a_two_minute_floor() {
        let s = Supervision::default();
        assert_eq!(
            s.stale_after(Duration::from_secs(5)),
            Duration::from_secs(120)
        );
        assert_eq!(
            s.stale_after(Duration::from_secs(30)),
            Duration::from_secs(150)
        );
        assert_eq!(
            s.stale_after(Duration::from_secs(60)),
            Duration::from_secs(300)
        );
    }

    #[test]
    fn log_every_lets_one_through_per_interval() {
        let mut l = LogEvery::new(Duration::from_secs(600));
        let t0 = Instant::now();
        assert!(l.due_at(t0));
        assert!(!l.due_at(t0 + Duration::from_secs(599)));
        assert!(l.due_at(t0 + Duration::from_secs(600)));
        assert!(!l.due_at(t0 + Duration::from_secs(601)));
    }
}
