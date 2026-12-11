//! Wake detection for Fred (R8).
//!
//! While a Mac sleeps its monotonic clock stops and its wall clock does not.
//! Every [`CHECK_EVERY`] the detector compares how far each moved since the
//! last look; a wall clock that ran more than [`WAKE_GAP`] ahead means the
//! machine was asleep (or the network was gone for a while): Fred's sources
//! are behind, so they are marked "catching up" and read at once.
//!
//! The wall clock is injected ([`Clock`]) so a test can jump it; the monotonic
//! side is tokio's, so a test with paused time steps it in exact amounts. The
//! detector logs nothing but the closed word "wake detected".

use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::info;

/// How often the two clocks are compared.
pub const CHECK_EVERY: Duration = Duration::from_secs(10);

/// How far the wall clock must run ahead of the monotonic one to count as a wake.
pub const WAKE_GAP: Duration = Duration::from_secs(30);

/// The wall clock, replaceable so a test can jump it.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> SystemTime + Send + Sync>);

impl Clock {
    pub fn system() -> Self {
        Self(Arc::new(SystemTime::now))
    }

    /// A clock that reads `now` each time it is asked.
    pub fn from_fn(now: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    fn now(&self) -> SystemTime {
        (self.0)()
    }
}

/// True when the wall clock moved more than [`WAKE_GAP`] beyond the monotonic one.
/// A wall clock that stepped back is never a wake.
pub fn is_wake(wall_elapsed: Option<Duration>, mono_elapsed: Duration) -> bool {
    wall_elapsed.is_some_and(|wall| wall.saturating_sub(mono_elapsed) > WAKE_GAP)
}

/// Watch for wakes; call `on_wake` for each. Runs until the task is aborted.
pub fn spawn(clock: Clock, on_wake: impl Fn() + Send + 'static) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut wall = clock.now();
        let mut mono = Instant::now();
        loop {
            tokio::time::sleep(CHECK_EVERY).await;
            let (wall_now, mono_now) = (clock.now(), Instant::now());
            let wall_elapsed = wall_now.duration_since(wall).ok();
            let mono_elapsed = mono_now.saturating_duration_since(mono);
            (wall, mono) = (wall_now, mono_now);
            if is_wake(wall_elapsed, mono_elapsed) {
                info!("fred: wake detected");
                on_wake();
            }
        }
    })
}

/// The daemon's wake counter: it goes up by one at each wake, and the Fred
/// broadcaster subscribes to it.
fn counter() -> &'static watch::Sender<u64> {
    static WAKES: OnceLock<watch::Sender<u64>> = OnceLock::new();
    WAKES.get_or_init(|| watch::channel(0).0)
}

/// Notified (the value changes) at each detected wake.
pub fn subscribe() -> watch::Receiver<u64> {
    counter().subscribe()
}

/// Production: detect wakes on the system clocks, count them and ask every
/// Fred source to read at once.
pub fn start() -> JoinHandle<()> {
    spawn(Clock::system(), || {
        counter().send_modify(|n| *n += 1);
        crate::data::fred_refresh::request_all_now();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Mutex;
    use std::time::UNIX_EPOCH;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    // ── is_wake ───────────────────────────────────────────────────────────────

    #[test]
    fn a_wall_clock_far_ahead_of_the_monotonic_one_is_a_wake() {
        assert!(is_wake(Some(secs(600)), secs(10)), "ten minutes asleep");
        assert!(is_wake(Some(secs(3600 * 8)), secs(10)), "a night asleep");
        assert!(
            is_wake(Some(secs(41)), secs(10)),
            "31 s beyond the monotonic step"
        );
    }

    #[test]
    fn clocks_that_move_together_are_not_a_wake() {
        assert!(!is_wake(Some(secs(10)), secs(10)), "a normal tick");
        assert!(!is_wake(Some(secs(11)), secs(10)), "a little jitter");
        assert!(
            !is_wake(Some(secs(3600)), secs(3600)),
            "a long gap both clocks saw"
        );
    }

    #[test]
    fn a_jump_under_thirty_seconds_is_not_a_wake() {
        assert!(!is_wake(Some(secs(35)), secs(10)), "25 s beyond");
        assert!(!is_wake(Some(secs(39)), secs(10)), "29 s beyond");
    }

    #[test]
    fn a_wall_clock_that_stepped_back_or_stood_still_is_not_a_wake() {
        assert!(!is_wake(None, secs(10)), "the wall clock went backwards");
        assert!(
            !is_wake(Some(Duration::ZERO), secs(10)),
            "no wall time passed"
        );
        assert!(
            !is_wake(Some(secs(5)), secs(10)),
            "the monotonic clock ran ahead"
        );
    }

    #[test]
    fn the_documented_thresholds_are_ten_seconds_and_thirty_seconds() {
        assert_eq!(CHECK_EVERY, secs(10));
        assert_eq!(WAKE_GAP, secs(30));
    }

    // ── the detector ──────────────────────────────────────────────────────────

    /// A detector over a wall clock the test moves, and a count of the wakes it
    /// reported. Tokio's time is paused, so one `tick` is exactly 10 s of
    /// monotonic time; the wall clock moves by 10 s plus whatever `extra` says.
    struct Rig {
        wall: Arc<Mutex<SystemTime>>,
        wakes: Arc<AtomicUsize>,
        handle: JoinHandle<()>,
    }

    impl Rig {
        async fn start() -> Rig {
            let wall = Arc::new(Mutex::new(UNIX_EPOCH + secs(1_800_000_000)));
            let wakes = Arc::new(AtomicUsize::new(0));
            let (reader, counter) = (wall.clone(), wakes.clone());
            let handle = spawn(Clock::from_fn(move || *reader.lock().unwrap()), move || {
                counter.fetch_add(1, SeqCst);
            });
            let rig = Rig {
                wall,
                wakes,
                handle,
            };
            rig.settle().await;
            rig
        }

        /// Let the spawned task run until it waits again.
        async fn settle(&self) {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        }

        /// One check interval of monotonic time; the wall clock moves the same
        /// plus `extra_forward` (or minus `extra_back`).
        async fn tick(&self, extra_forward: Duration, extra_back: Duration) {
            {
                let mut wall = self.wall.lock().unwrap();
                *wall = (*wall + CHECK_EVERY + extra_forward)
                    .checked_sub(extra_back)
                    .expect("the test clock stays after the epoch");
            }
            tokio::time::advance(CHECK_EVERY).await;
            self.settle().await;
        }

        async fn normal_tick(&self) {
            self.tick(Duration::ZERO, Duration::ZERO).await;
        }

        fn wakes(&self) -> usize {
            self.wakes.load(SeqCst)
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_ten_minute_wall_clock_jump_in_one_ten_second_step_is_one_wake() {
        let rig = Rig::start().await;
        rig.normal_tick().await;
        assert_eq!(rig.wakes(), 0);

        rig.tick(secs(600), Duration::ZERO).await;
        assert_eq!(rig.wakes(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_is_reported_once_and_the_ticks_after_it_are_quiet() {
        let rig = Rig::start().await;
        rig.tick(secs(600), Duration::ZERO).await;
        assert_eq!(rig.wakes(), 1);
        for _ in 0..5 {
            rig.normal_tick().await;
        }
        assert_eq!(rig.wakes(), 1, "the baseline moved to the post-wake clocks");
    }

    #[tokio::test(start_paused = true)]
    async fn every_wake_is_reported() {
        let rig = Rig::start().await;
        rig.tick(secs(600), Duration::ZERO).await;
        rig.normal_tick().await;
        rig.tick(secs(8 * 3600), Duration::ZERO).await;
        assert_eq!(rig.wakes(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn ticks_where_both_clocks_agree_never_report_a_wake() {
        let rig = Rig::start().await;
        for _ in 0..30 {
            rig.normal_tick().await;
        }
        assert_eq!(rig.wakes(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wall_clock_stepping_back_is_not_a_wake_and_neither_is_the_tick_after() {
        let rig = Rig::start().await;
        rig.normal_tick().await;
        // The operator (or NTP) sets the clock back by ten minutes.
        rig.tick(Duration::ZERO, secs(600)).await;
        assert_eq!(rig.wakes(), 0);
        rig.normal_tick().await;
        rig.normal_tick().await;
        assert_eq!(rig.wakes(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_extra_wall_clock_jump_of_twenty_five_seconds_is_not_a_wake() {
        let rig = Rig::start().await;
        rig.tick(secs(25), Duration::ZERO).await;
        assert_eq!(rig.wakes(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_extra_wall_clock_jump_of_thirty_one_seconds_is_a_wake() {
        let rig = Rig::start().await;
        rig.tick(secs(31), Duration::ZERO).await;
        assert_eq!(rig.wakes(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_detector_is_idle_between_checks() {
        // Half an interval of monotonic time with a big wall jump: not looked at yet.
        let rig = Rig::start().await;
        *rig.wall.lock().unwrap() += secs(600);
        tokio::time::advance(CHECK_EVERY / 2).await;
        rig.settle().await;
        assert_eq!(rig.wakes(), 0, "the next look is at the interval");
        tokio::time::advance(CHECK_EVERY / 2).await;
        rig.settle().await;
        assert_eq!(rig.wakes(), 1);
    }
}
