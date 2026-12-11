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

/// True when the wall clock moved [`WAKE_GAP`] or more beyond the monotonic one.
/// A wall clock that stepped back is never a wake.
pub fn is_wake(wall_elapsed: Option<Duration>, mono_elapsed: Duration) -> bool {
    wall_elapsed.is_some_and(|wall| wall.saturating_sub(mono_elapsed) >= WAKE_GAP)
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
