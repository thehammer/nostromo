//! Keeps a Mac reachable for paired devices while its displays sleep.
//!
//! While every condition holds (lid open or an external display attached; on
//! mains or battery at/above the threshold; a device can reach this Mac
//! through this daemon; the switch is on) the daemon holds an IOKit
//! `PreventUserIdleSystemSleep` assertion. A display assertion is never
//! taken: displays sleep and lock as usual, and a sleep the user asks for
//! (Apple menu, power button, lid close with no display) is never overridden,
//! because macOS does not let this assertion type block those.
//!
//! The held assertion lives in a [`Guard`] whose `Drop` releases it, so every
//! exit path of the service (including a panic) lets go of it. Every platform
//! call (IOKit, CoreGraphics, IOPM) runs on one dedicated thread, never on an
//! async worker; the service task re-evaluates every 30 s and at once on a
//! switch change or a device registry epoch change, and bounds each call: a
//! facts read that takes longer than [`Timing::facts_timeout`] publishes
//! `facts_unavailable` (and releases) and is tried again next tick, never
//! stacked. A supervisor restarts a service that panicked, after a growing
//! back-off, and gives up (`stopped`) after [`Timing::max_restarts`] tries.
//! The switch releases through the guard directly, so it works even when the
//! service is gone. An assertion belongs to its process, so a crash or
//! restart never leaks one.
//!
//! **Privacy.** Closed facts only (enum reasons, a power kind, a battery
//! percentage). No names, ids or paths are logged, and the state frame goes
//! to local peers only.
//!
//! macOS only; elsewhere the module compiles and reports `unsupported`. See
//! `docs/keep-awake.md`.

pub mod decide;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod platform;
pub mod wire;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, error, info, warn};

use self::decide::{decide, Inputs, Power};
use self::platform::{AssertionToken, PowerFacts, PowerPlatform};
pub use self::wire::KeepAwakeState;
use self::wire::{PowerKind, Reason, Status};
use crate::ipc::protocol::ServerMsg;

/// How often the facts are re-read.
pub const POLL: Duration = Duration::from_secs(30);

/// The assertion's name, shown by `pmset -g assertions`.
pub const ASSERTION_NAME: &str =
    "Nostromo: keeping this Mac reachable for paired devices (displays still sleep)";

/// The battery percentage is published when it crosses a step of this many
/// points (or when anything else changes).
const BATTERY_STEP: u8 = 5;

/// Paired, for a satellite: it cannot see the primary's device list, so this
/// is "the uplink to the primary is configured": a non-empty URL and a token
/// file that exists. A momentarily disconnected uplink still counts.
pub fn satellite_paired(uplink: Option<&crate::config::UplinkConfig>) -> bool {
    uplink.is_some_and(|u| !u.url.trim().is_empty() && u.token_path.exists())
}

/// Paired, for a primary: the WebSocket listener is on (`registry` is `Some`
/// only then) and at least one device record is not revoked.
pub fn primary_paired(registry: Option<&crate::ipc::devices::DeviceRegistry>) -> bool {
    registry.is_some_and(|r| r.has_active_device())
}

/// The clock of the service. The defaults are the product's; tests shrink them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often the facts are re-read.
    pub poll: Duration,
    /// A platform call that takes longer than this is treated as stalled.
    pub facts_timeout: Duration,
    /// The first restart delay after a panic; it doubles each attempt.
    pub restart_backoff: Duration,
    /// Restarts in a row (without a good evaluation between) before giving up.
    pub max_restarts: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: POLL,
            facts_timeout: Duration::from_secs(5),
            restart_backoff: Duration::from_secs(1),
            max_restarts: 5,
        }
    }
}

/// What [`spawn`] needs.
pub struct Deps {
    pub platform: Box<dyn PowerPlatform>,
    /// The switch's starting value (`[keep_awake] enabled`).
    pub enabled: bool,
    /// The config file the switch is written to.
    pub config_path: PathBuf,
    /// Can a device reach this Mac through this daemon? Re-run every tick.
    pub paired: Box<dyn Fn() -> bool + Send + Sync>,
    pub broadcast_tx: broadcast::Sender<ServerMsg>,
    /// The device registry's epoch (revoke, admin change).
    pub epoch_rx: Option<watch::Receiver<u64>>,
    pub timing: Timing,
}

/// A handle to the running service.
#[derive(Clone)]
pub struct KeepAwakeHandle {
    pub state_rx: watch::Receiver<KeepAwakeState>,
    enabled_tx: watch::Sender<bool>,
    cmd_tx: mpsc::UnboundedSender<oneshot::Sender<()>>,
    config_path: PathBuf,
    shared: Arc<Shared>,
}

impl KeepAwakeHandle {
    /// The config file the Settings switch writes.
    pub fn config_path(&self) -> &std::path::Path {
        &self.config_path
    }

    /// Flip the switch. Turning it off releases at once and through the guard
    /// itself, so it works while the service is restarting or gone. `Err`
    /// means the service has stopped for good (the value is still stored and
    /// an assertion is still released).
    pub fn set_enabled(&self, enabled: bool) -> Result<(), &'static str> {
        self.enabled_tx.send_replace(enabled);
        self.shared.state_tx.send_if_modified(|s| {
            if s.enabled == enabled {
                false
            } else {
                s.enabled = enabled;
                true
            }
        });
        if !enabled {
            let guard = Arc::clone(&self.shared.guard);
            // A detached thread: a platform call never runs on the caller's
            // (async) thread, and a stalled one cannot block the switch.
            let _ = std::thread::Builder::new()
                .name("keep-awake-release".into())
                .spawn(move || {
                    let _ = guard.release_catching_panic();
                });
        }
        if self.shared.stopped.load(Ordering::Acquire) {
            Err("keep_awake_stopped")
        } else {
            Ok(())
        }
    }

    /// Release the assertion and stop holding for good (shutdown path).
    pub async fn release_now(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(tx).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
        } else {
            self.shared.stopped.store(true, Ordering::Release);
            let _ = release_off_thread(&self.shared.guard).await;
        }
    }

    pub fn state(&self) -> KeepAwakeState {
        self.state_rx.borrow().clone()
    }
}

/// Start the service. It returns at once: the state is a closed
/// `facts_unavailable` placeholder until the first evaluation (on the platform
/// thread) lands, which never blocks the daemon's startup.
pub fn spawn(deps: Deps) -> KeepAwakeHandle {
    let Deps {
        platform,
        enabled,
        config_path,
        paired,
        broadcast_tx,
        epoch_rx,
        timing,
    } = deps;
    let (enabled_tx, enabled_rx) = watch::channel(enabled);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (state_tx, state_rx) = watch::channel(placeholder(enabled, Reason::FactsUnavailable));
    let platform: Arc<dyn PowerPlatform> = Arc::from(platform);
    let guard = Arc::new(Guard::new(Arc::clone(&platform)));
    let shared = Arc::new(Shared {
        guard: Arc::clone(&guard),
        state_tx,
        stopped: AtomicBool::new(false),
    });
    let service = Service {
        core: Arc::new(Core {
            platform,
            paired,
            guard,
        }),
        worker: Worker::start(),
        pending: None,
        latched_low: false,
        take_failing: false,
        release_failing: false,
        stall_logged: false,
        healthy: false,
        publisher: Publisher {
            shared: Arc::clone(&shared),
            broadcast_tx,
        },
        timing,
    };
    tokio::spawn(supervise(service, enabled_rx, epoch_rx, cmd_rx));
    KeepAwakeHandle {
        state_rx,
        enabled_tx,
        cmd_tx,
        config_path,
        shared,
    }
}

fn placeholder(enabled: bool, reason: Reason) -> KeepAwakeState {
    KeepAwakeState {
        enabled,
        status: Status::NotHolding,
        reason,
        power: PowerKind::Unknown,
        battery_percent: None,
    }
}

/// What the handle, the supervisor and the service share.
struct Shared {
    guard: Arc<Guard>,
    state_tx: watch::Sender<KeepAwakeState>,
    /// The service ended for good (shutdown, or it gave up).
    stopped: AtomicBool,
}

/// Owns the held assertion. `Drop` releases it, so it is let go on every exit
/// path, including unwinding. The token is kept until a release succeeds.
struct Guard {
    platform: Arc<dyn PowerPlatform>,
    token: Mutex<Option<AssertionToken>>,
    held: AtomicBool,
}

impl Guard {
    fn new(platform: Arc<dyn PowerPlatform>) -> Self {
        Self {
            platform,
            token: Mutex::new(None),
            held: AtomicBool::new(false),
        }
    }

    /// A panic mid-call must never wedge the guard: the data is a plain token.
    fn lock(&self) -> MutexGuard<'_, Option<AssertionToken>> {
        self.token.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    /// Hold the assertion; a no-op when already held.
    fn take(&self, name: &str) -> Result<(), i32> {
        let mut token = self.lock();
        if token.is_none() {
            *token = Some(self.platform.take(name)?);
            self.held.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Let go; a no-op when nothing is held. On `Err` the token stays.
    fn release(&self) -> Result<(), i32> {
        let mut token = self.lock();
        if let Some(t) = *token {
            self.platform.release(t)?;
            *token = None;
            self.held.store(false, Ordering::Release);
        }
        Ok(())
    }

    /// [`Guard::release`] that turns a platform panic into a failure.
    fn release_catching_panic(&self) -> Result<(), i32> {
        catch_unwind(AssertUnwindSafe(|| self.release())).unwrap_or(Err(-1))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.release_catching_panic();
    }
}

/// Release on a blocking-pool thread, so a slow call never holds an async one.
async fn release_off_thread(guard: &Arc<Guard>) -> Result<(), i32> {
    let guard = Arc::clone(guard);
    tokio::task::spawn_blocking(move || guard.release_catching_panic())
        .await
        .unwrap_or(Err(-1))
}

type Job = Box<dyn FnOnce() + Send>;

/// One long-lived thread that runs every platform call. If a job panics the
/// thread ends, and the caller sees its reply channel close.
struct Worker {
    tx: Option<std::sync::mpsc::Sender<Job>>,
}

impl Worker {
    fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let started = std::thread::Builder::new()
            .name("keep-awake".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            });
        Self {
            tx: started.ok().map(|_| tx),
        }
    }

    /// Queue `f`; `None` when the thread is gone.
    fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Option<oneshot::Receiver<T>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .as_ref()?
            .send(Box::new(move || {
                let _ = reply_tx.send(f());
            }))
            .ok()?;
        Some(reply_rx)
    }
}

/// What one evaluation found, computed on the platform thread.
struct Eval {
    state: KeepAwakeState,
    latched_low: bool,
    take_error: Option<i32>,
    release_error: Option<i32>,
}

/// Everything an evaluation touches. Runs on the platform thread only.
struct Core {
    platform: Arc<dyn PowerPlatform>,
    paired: Box<dyn Fn() -> bool + Send + Sync>,
    guard: Arc<Guard>,
}

impl Core {
    fn evaluate(&self, enabled: bool, latched_low: bool) -> Eval {
        let (lid, external_displays, power, battery_percent) = match self.platform.read() {
            Ok(PowerFacts {
                lid,
                external_displays,
                power,
                battery_percent,
            }) => (lid, external_displays, power, battery_percent),
            Err(_) => (decide::Lid::None, None, Power::Unknown, None),
        };
        let decision = decide(&Inputs {
            supported: self.platform.supported(),
            enabled,
            paired: (self.paired)(),
            lid,
            external_displays,
            power,
            battery_percent,
            latched_low,
        });

        let mut reason = decision.reason;
        let (mut take_error, mut release_error) = (None, None);
        if decision.hold {
            if let Err(code) = self.guard.take(ASSERTION_NAME) {
                take_error = Some(code);
                reason = Reason::AssertionFailed;
            }
        } else if let Err(code) = self.guard.release() {
            // Still held: say so, and try again next tick.
            release_error = Some(code);
            reason = Reason::AssertionFailed;
        }

        Eval {
            state: KeepAwakeState {
                enabled,
                status: if self.guard.is_held() {
                    Status::Holding
                } else {
                    Status::NotHolding
                },
                reason,
                power: match power {
                    Power::Mains => PowerKind::Mains,
                    Power::Battery => PowerKind::Battery,
                    Power::Unknown => PowerKind::Unknown,
                },
                battery_percent,
            },
            latched_low: decision.latched_low,
            take_error,
            release_error,
        }
    }
}

/// Publishes the state: to the watch channel and, on a change, to local peers.
struct Publisher {
    shared: Arc<Shared>,
    broadcast_tx: broadcast::Sender<ServerMsg>,
}

impl Publisher {
    /// Everything but the battery percentage matches.
    fn coarse_same(a: &KeepAwakeState, b: &KeepAwakeState) -> bool {
        a.enabled == b.enabled && a.status == b.status && a.reason == b.reason && a.power == b.power
    }

    /// A change worth publishing: the decision or a coarse fact, or the
    /// percentage crossing a [`BATTERY_STEP`]-point step.
    fn differs(a: &KeepAwakeState, b: &KeepAwakeState) -> bool {
        !Self::coarse_same(a, b)
            || a.battery_percent.map(|p| p / BATTERY_STEP)
                != b.battery_percent.map(|p| p / BATTERY_STEP)
    }

    fn publish(&self, state: KeepAwakeState) {
        let mut decision_changed = false;
        let changed = self.shared.state_tx.send_if_modified(|cur| {
            if !Self::differs(cur, &state) {
                return false;
            }
            decision_changed = !Self::coarse_same(cur, &state);
            *cur = state.clone();
            true
        });
        if !changed {
            return;
        }
        // Info only when the decision or a coarse fact changed; a battery
        // step is debug (and still broadcast, so Settings shows it).
        if decision_changed {
            info!(
                reason = ?state.reason,
                status = ?state.status,
                power = ?state.power,
                "keep-awake changed"
            );
        } else {
            debug!(battery_percent = ?state.battery_percent, "keep-awake battery step");
        }
        let _ = self.broadcast_tx.send(ServerMsg::KeepAwakeState { state });
    }
}

/// How a run of the service ended.
enum Exit {
    Shutdown,
    Panicked,
}

struct Service {
    core: Arc<Core>,
    worker: Worker,
    /// A call that timed out and has not answered yet: never stack another.
    pending: Option<oneshot::Receiver<Eval>>,
    latched_low: bool,
    /// A take failed and has been logged; quiet until one succeeds.
    take_failing: bool,
    release_failing: bool,
    stall_logged: bool,
    /// An evaluation succeeded since the last (re)start.
    healthy: bool,
    publisher: Publisher,
    timing: Timing,
}

impl Service {
    async fn run(
        &mut self,
        enabled_rx: &mut watch::Receiver<bool>,
        epoch_rx: &mut Option<watch::Receiver<u64>>,
        cmd_rx: &mut mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    ) -> Exit {
        let poll = self.timing.poll;
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + poll, poll);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_wall: DateTime<Utc> = Utc::now();
        // The first evaluation, on the platform thread.
        let enabled = *enabled_rx.borrow();
        if self.evaluate(enabled).await.is_err() {
            return Exit::Panicked;
        }
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    // The monotonic clock stops during sleep; the wall clock
                    // shows a gap after a wake.
                    let now = Utc::now();
                    if (now - last_wall).to_std().is_ok_and(|gap| gap > poll * 2) {
                        debug!("keep-awake: woke");
                    }
                    last_wall = now;
                }
                r = enabled_rx.changed() => {
                    if r.is_err() {
                        return self.shut_down(None).await;
                    }
                }
                changed = async {
                    match epoch_rx.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if changed.is_err() {
                        // The registry is gone: never poll a closed channel.
                        *epoch_rx = None;
                    }
                }
                cmd = cmd_rx.recv() => {
                    return self.shut_down(cmd).await;
                }
            }
            let enabled = *enabled_rx.borrow();
            if self.evaluate(enabled).await.is_err() {
                return Exit::Panicked;
            }
        }
    }

    /// Release, acknowledge a waiting caller, and stop for good.
    async fn shut_down(&self, ack: Option<oneshot::Sender<()>>) -> Exit {
        self.publisher.shared.stopped.store(true, Ordering::Release);
        let _ = release_off_thread(&self.core.guard).await;
        if let Some(ack) = ack {
            let _ = ack.send(());
        }
        Exit::Shutdown
    }

    /// One evaluation. `Err` means the platform thread panicked.
    async fn evaluate(&mut self, enabled: bool) -> Result<(), ()> {
        if let Some(mut earlier) = self.pending.take() {
            match earlier.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {
                    // Still stalled: do not queue another call behind it.
                    self.pending = Some(earlier);
                    self.publish_stalled(enabled).await;
                    return Ok(());
                }
                Err(oneshot::error::TryRecvError::Closed) => return Err(()),
                // It answered late; its result is stale.
                Ok(_) => {}
            }
        }
        let core = Arc::clone(&self.core);
        let latched_low = self.latched_low;
        let Some(mut reply) = self.worker.run(move || core.evaluate(enabled, latched_low)) else {
            return Err(());
        };
        match tokio::time::timeout(self.timing.facts_timeout, &mut reply).await {
            Ok(Ok(eval)) => self.apply(eval),
            Ok(Err(_)) => return Err(()),
            Err(_) => {
                self.pending = Some(reply);
                self.publish_stalled(enabled).await;
            }
        }
        Ok(())
    }

    fn apply(&mut self, eval: Eval) {
        self.healthy = true;
        self.stall_logged = false;
        self.latched_low = eval.latched_low;
        if let Some(code) = eval.take_error {
            if !self.take_failing {
                warn!(io_return = code, "keep-awake: macOS refused the assertion");
            }
        }
        self.take_failing = eval.take_error.is_some();
        if let Some(code) = eval.release_error {
            if !self.release_failing {
                warn!(
                    io_return = code,
                    "keep-awake: macOS would not release the assertion; retrying"
                );
            }
        }
        self.release_failing = eval.release_error.is_some();
        self.publisher.publish(eval.state);
    }

    /// The platform did not answer in time: fail toward not holding.
    async fn publish_stalled(&mut self, enabled: bool) {
        if !self.stall_logged {
            warn!("keep-awake: a platform call is not answering; not holding until it does");
            self.stall_logged = true;
        }
        let _ = tokio::time::timeout(
            self.timing.facts_timeout,
            release_off_thread(&self.core.guard),
        )
        .await;
        let mut state = placeholder(enabled, Reason::FactsUnavailable);
        if self.core.guard.is_held() {
            state.status = Status::Holding;
        }
        self.publisher.publish(state);
    }

    /// A fresh platform thread; the guard (and any held token) carries over.
    fn restart(&mut self) {
        self.worker = Worker::start();
        self.pending = None;
        self.healthy = false;
    }
}

/// Run the service; when it panics release, say so, wait, and run it again.
/// After `max_restarts` failures in a row it stays stopped.
async fn supervise(
    mut service: Service,
    mut enabled_rx: watch::Receiver<bool>,
    mut epoch_rx: Option<watch::Receiver<u64>>,
    mut cmd_rx: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
) {
    let mut failures: u32 = 0;
    loop {
        if let Exit::Shutdown = service
            .run(&mut enabled_rx, &mut epoch_rx, &mut cmd_rx)
            .await
        {
            return;
        }
        // The platform thread panicked: let go first, then say so.
        let _ = release_off_thread(&service.core.guard).await;
        if service.healthy {
            failures = 0;
        }
        failures += 1;
        let enabled = *enabled_rx.borrow();
        let mut stopped = placeholder(enabled, Reason::Stopped);
        if service.core.guard.is_held() {
            stopped.status = Status::Holding;
        }
        service.publisher.publish(stopped);
        if failures > service.timing.max_restarts {
            error!(
                failures,
                "keep-awake service keeps failing; it stays stopped until the daemon restarts"
            );
            service
                .publisher
                .shared
                .stopped
                .store(true, Ordering::Release);
            // Still answer the switch and shutdown: nothing re-takes.
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        let _ = release_off_thread(&service.core.guard).await;
                        if let Some(ack) = cmd {
                            let _ = ack.send(());
                        }
                        return;
                    }
                    r = enabled_rx.changed() => {
                        if r.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let delay = service.timing.restart_backoff * 2u32.saturating_pow(failures - 1);
        warn!(
            failures,
            ?delay,
            "keep-awake service panicked; released the assertion, restarting"
        );
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            cmd = cmd_rx.recv() => {
                service.publisher.shared.stopped.store(true, Ordering::Release);
                let _ = release_off_thread(&service.core.guard).await;
                if let Some(ack) = cmd {
                    let _ = ack.send(());
                }
                return;
            }
        }
        service.restart();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    use super::decide::Lid;
    use super::platform::{FakeOp, FakePower, NoPower};
    use super::*;

    // The platform runs on a real OS thread, so these tests use real time with
    // a tiny `Timing` and wait for conditions instead of sleeping.

    fn facts() -> PowerFacts {
        PowerFacts {
            lid: Lid::Open,
            external_displays: Some(0),
            power: Power::Mains,
            battery_percent: None,
        }
    }

    fn quick() -> Timing {
        Timing {
            poll: Duration::from_millis(40),
            facts_timeout: Duration::from_millis(1000),
            restart_backoff: Duration::from_millis(20),
            max_restarts: 3,
        }
    }

    /// No tick will happen during a test: only a switch or epoch change evaluates.
    fn no_ticks() -> Timing {
        Timing {
            poll: Duration::from_secs(60),
            ..quick()
        }
    }

    struct Rig {
        fake: FakePower,
        handle: KeepAwakeHandle,
        paired: Arc<AtomicBool>,
        panic_in_paired: Arc<AtomicBool>,
        rx: broadcast::Receiver<ServerMsg>,
        epoch_tx: watch::Sender<u64>,
    }

    impl Rig {
        fn bump(&self) {
            self.epoch_tx.send_modify(|e| *e += 1);
        }
        fn state(&self) -> KeepAwakeState {
            self.handle.state()
        }
        async fn wait_holding(&self) {
            wait_until("holding", || {
                let s = self.state();
                s.status == Status::Holding && s.reason == Reason::Holding
            })
            .await;
        }
    }

    fn rig_with(fake: FakePower, timing: Timing) -> Rig {
        let paired = Arc::new(AtomicBool::new(true));
        let panic_in_paired = Arc::new(AtomicBool::new(false));
        let (btx, rx) = broadcast::channel(64);
        let (epoch_tx, epoch_rx) = watch::channel(0);
        let (p, pp) = (Arc::clone(&paired), Arc::clone(&panic_in_paired));
        let handle = spawn(Deps {
            platform: Box::new(fake.clone()),
            enabled: true,
            config_path: PathBuf::from("/nonexistent/config.toml"),
            paired: Box::new(move || {
                if pp.swap(false, Ordering::SeqCst) {
                    panic!("paired closure panicked");
                }
                p.load(Ordering::Relaxed)
            }),
            broadcast_tx: btx,
            epoch_rx: Some(epoch_rx),
            timing,
        });
        Rig {
            fake,
            handle,
            paired,
            panic_in_paired,
            rx,
            epoch_tx,
        }
    }

    fn rig(timing: Timing) -> Rig {
        rig_with(FakePower::new(facts()), timing)
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The next broadcast keep-awake frame matching `pred` (earlier frames are skipped).
    async fn next_frame(
        rx: &mut broadcast::Receiver<ServerMsg>,
        what: &str,
        mut pred: impl FnMut(&KeepAwakeState) -> bool,
    ) -> KeepAwakeState {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match rx.try_recv() {
                Ok(ServerMsg::KeepAwakeState { state }) => {
                    if pred(&state) {
                        return state;
                    }
                }
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(broadcast::error::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for frame: {what}"
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(broadcast::error::TryRecvError::Closed) => panic!("closed waiting: {what}"),
            }
        }
    }

    fn drain_frames(rx: &mut broadcast::Receiver<ServerMsg>) -> Vec<KeepAwakeState> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let ServerMsg::KeepAwakeState { state } = msg {
                out.push(state);
            }
        }
        out
    }

    /// A few polls: for "nothing happened" assertions.
    async fn a_few_polls() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    fn uplink(url: &str, token_path: PathBuf) -> crate::config::UplinkConfig {
        let text = format!(
            "url = {url:?}\ntoken_path = {:?}\n",
            token_path.to_string_lossy()
        );
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn a_satellite_is_paired_when_its_uplink_is_configured() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        assert!(!satellite_paired(None));
        assert!(!satellite_paired(Some(&uplink(
            "ws://p:47101",
            token.clone()
        ))));
        std::fs::write(&token, "t").unwrap();
        assert!(satellite_paired(Some(&uplink(
            "ws://p:47101",
            token.clone()
        ))));
        assert!(!satellite_paired(Some(&uplink("  ", token))));
    }

    #[test]
    fn a_primary_is_paired_with_an_unrevoked_device_and_the_listener_on() {
        let dir = tempfile::tempdir().unwrap();
        let reg =
            crate::ipc::devices::DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        assert!(!primary_paired(Some(&reg)));
        reg.redeem(
            "iPhone",
            crate::ipc::devices::DeviceKind::Iphone,
            None,
            None,
        )
        .unwrap();
        assert!(primary_paired(Some(&reg)));
        assert!(!primary_paired(None), "listener off");
    }

    // ---- the everyday behaviour ----

    #[tokio::test]
    async fn takes_once_while_facts_hold_across_ticks() {
        let r = rig(quick());
        r.wait_holding().await;
        wait_until("several ticks", || r.fake.reads() >= 5).await;
        assert_eq!(r.fake.takes(), vec![ASSERTION_NAME.to_owned()]);
        assert_eq!(r.fake.releases(), 0);
    }

    #[tokio::test]
    async fn turning_the_switch_off_releases_without_waiting_for_a_tick() {
        let r = rig(no_ticks());
        r.wait_holding().await;
        r.handle.set_enabled(false).unwrap();
        wait_until("released", || r.fake.releases() == 1).await;
        wait_until("switched off", || {
            let s = r.state();
            s.status == Status::NotHolding && s.reason == Reason::SwitchedOff
        })
        .await;
        r.handle.set_enabled(true).unwrap();
        wait_until("taken again", || r.fake.takes().len() == 2).await;
        r.wait_holding().await;
    }

    #[tokio::test]
    async fn a_fact_flip_is_not_noticed_until_the_next_tick() {
        let r = rig(no_ticks());
        r.wait_holding().await;
        r.fake.set_facts(PowerFacts {
            lid: Lid::Closed,
            ..facts()
        });
        a_few_polls().await;
        assert_eq!(r.fake.releases(), 0, "no tick, no re-read");
    }

    #[tokio::test]
    async fn a_fact_flip_releases_at_the_next_tick() {
        let r = rig(quick());
        r.wait_holding().await;
        r.fake.set_facts(PowerFacts {
            lid: Lid::Closed,
            ..facts()
        });
        wait_until("released", || r.fake.releases() == 1).await;
        wait_until("lid closed", || r.state().reason == Reason::LidClosed).await;
    }

    #[tokio::test]
    async fn a_registry_epoch_change_re_evaluates_at_once() {
        let r = rig(no_ticks());
        r.wait_holding().await;
        r.paired.store(false, Ordering::Relaxed);
        r.bump();
        wait_until("released", || r.fake.releases() == 1).await;
        wait_until("no device paired", || {
            r.state().reason == Reason::NoDevicePaired
        })
        .await;
    }

    #[tokio::test]
    async fn a_failed_take_is_reported_then_retried_on_the_next_tick() {
        let fake = FakePower::new(facts());
        fake.fail_next_takes(1);
        let timing = Timing {
            poll: Duration::from_millis(400),
            ..quick()
        };
        let r = rig_with(fake.clone(), timing);
        wait_until("assertion failed", || {
            let s = r.state();
            s.status == Status::NotHolding && s.reason == Reason::AssertionFailed
        })
        .await;
        r.wait_holding().await;
        assert_eq!(fake.takes().len(), 1);
    }

    #[tokio::test]
    async fn release_now_releases_and_nothing_re_takes() {
        let r = rig(quick());
        r.wait_holding().await;
        r.handle.release_now().await;
        assert_eq!(r.fake.releases(), 1);
        a_few_polls().await;
        assert_eq!(r.fake.takes().len(), 1);
        assert_eq!(r.fake.releases(), 1);
        assert_eq!(r.handle.set_enabled(true), Err("keep_awake_stopped"));
    }

    #[tokio::test]
    async fn no_power_never_takes_and_reports_unsupported() {
        let (btx, _rx) = broadcast::channel(16);
        let handle = spawn(Deps {
            platform: Box::new(NoPower),
            enabled: true,
            config_path: PathBuf::new(),
            paired: Box::new(|| true),
            broadcast_tx: btx,
            epoch_rx: None,
            timing: quick(),
        });
        wait_until("unsupported", || {
            handle.state().reason == Reason::Unsupported
        })
        .await;
        assert_eq!(handle.state().status, Status::NotHolding);
    }

    #[tokio::test]
    async fn state_is_published_only_on_change() {
        let mut r = rig(quick());
        next_frame(&mut r.rx, "first state", |s| s.status == Status::Holding).await;
        a_few_polls().await;
        assert!(drain_frames(&mut r.rx).is_empty(), "no change, no frame");
        r.fake.set_facts(PowerFacts {
            power: Power::Battery,
            battery_percent: Some(80),
            ..facts()
        });
        next_frame(&mut r.rx, "power change", |s| s.power == PowerKind::Battery).await;
    }

    // ---- lid unknown ----

    #[tokio::test]
    async fn an_unreadable_lid_with_no_external_display_does_not_hold() {
        let fake = FakePower::new(PowerFacts {
            lid: Lid::Unknown,
            external_displays: Some(0),
            ..facts()
        });
        let r = rig_with(fake.clone(), quick());
        wait_until("lid unknown", || {
            let s = r.state();
            s.status == Status::NotHolding && s.reason == Reason::LidUnknown
        })
        .await;
        assert_eq!(fake.takes().len(), 0);
    }

    #[tokio::test]
    async fn an_unreadable_lid_with_an_external_display_holds() {
        let fake = FakePower::new(PowerFacts {
            lid: Lid::Unknown,
            external_displays: Some(1),
            ..facts()
        });
        let r = rig_with(fake, quick());
        r.wait_holding().await;
    }

    // ---- the epoch channel going away ----

    #[tokio::test]
    async fn a_dropped_epoch_channel_does_not_make_the_service_spin() {
        let r = rig(quick());
        r.wait_holding().await;
        let Rig { fake, epoch_tx, .. } = r;
        drop(epoch_tx);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = fake.reads();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let grown = fake.reads() - before;
        assert!(
            (2..=30).contains(&grown),
            "about one read per poll, got {grown}"
        );
    }

    // ---- panic recovery ----

    fn slow_backoff() -> Timing {
        Timing {
            restart_backoff: Duration::from_millis(500),
            ..quick()
        }
    }

    /// A rig that is Holding, with the frames so far discarded.
    async fn holding_rig() -> Rig {
        let mut r = rig(slow_backoff());
        r.wait_holding().await;
        let _ = drain_frames(&mut r.rx);
        r
    }

    /// The panic is armed. The service lets go, says `stopped`, keeps the
    /// switch working, and comes back by itself.
    async fn recovers_from_a_panic(mut r: Rig, heal: impl FnOnce(&Rig)) {
        let stopped = next_frame(&mut r.rx, "stopped", |s| s.reason == Reason::Stopped).await;
        assert_eq!(stopped.status, Status::NotHolding, "closed, not holding");
        // The assertion is released before `stopped` is announced. Judge only
        // while the back-off is still running.
        let was_stopped = r.state().reason == Reason::Stopped;
        let held = r.fake.held();
        if was_stopped && r.state().reason == Reason::Stopped {
            assert_eq!(held, 0, "the assertion is released while stopped");
        }
        heal(&r);

        // The switch still works while the service is down.
        assert_eq!(r.handle.set_enabled(false), Ok(()));
        assert_eq!(r.handle.set_enabled(true), Ok(()));

        // And the service comes back on its own.
        r.wait_holding().await;
        wait_until("held once", || r.fake.held() == 1).await;
        r.handle.set_enabled(false).unwrap();
        wait_until("off releases", || r.fake.held() == 0).await;
        r.handle.set_enabled(true).unwrap();
        r.wait_holding().await;
        wait_until("held again", || r.fake.held() == 1).await;
    }

    #[tokio::test]
    async fn a_panic_reading_the_facts_is_recovered_from() {
        let r = holding_rig().await;
        r.fake.panic_next(FakeOp::Read);
        r.bump();
        recovers_from_a_panic(r, |_| {}).await;
    }

    #[tokio::test]
    async fn a_panic_taking_the_assertion_is_recovered_from() {
        let r = holding_rig().await;
        r.handle.set_enabled(false).unwrap();
        wait_until("switched off", || {
            r.fake.held() == 0 && r.state().reason == Reason::SwitchedOff
        })
        .await;
        r.fake.panic_next(FakeOp::Take);
        r.handle.set_enabled(true).unwrap();
        recovers_from_a_panic(r, |_| {}).await;
    }

    #[tokio::test]
    async fn a_panic_releasing_the_assertion_is_recovered_from() {
        let r = holding_rig().await;
        r.fake.panic_next(FakeOp::Release);
        r.fake.set_facts(PowerFacts {
            lid: Lid::Closed,
            ..facts()
        });
        r.bump();
        recovers_from_a_panic(r, |r| r.fake.set_facts(facts())).await;
    }

    #[tokio::test]
    async fn a_panic_in_the_paired_check_is_recovered_from() {
        let r = holding_rig().await;
        r.panic_in_paired.store(true, Ordering::SeqCst);
        r.bump();
        recovers_from_a_panic(r, |_| {}).await;
    }

    #[tokio::test]
    async fn turning_the_switch_off_releases_even_if_the_release_panics_once() {
        let r = rig(quick());
        r.wait_holding().await;
        r.fake.panic_next(FakeOp::Release);
        r.handle.set_enabled(false).unwrap();
        wait_until("released", || r.fake.held() == 0).await;
        a_few_polls().await;
        assert_eq!(r.fake.held(), 0);
    }

    #[tokio::test]
    async fn a_service_that_keeps_panicking_stops_but_the_switch_still_releases() {
        let r = rig(quick());
        r.wait_holding().await;
        for _ in 0..10 {
            r.fake.panic_next(FakeOp::Read);
        }
        r.bump();
        wait_until("service gave up", || {
            r.handle.set_enabled(true) == Err("keep_awake_stopped")
        })
        .await;
        assert_eq!(r.handle.set_enabled(false), Err("keep_awake_stopped"));
        wait_until("released", || r.fake.held() == 0).await;
        let s = r.state();
        assert_eq!(s.reason, Reason::Stopped);
        assert_eq!(s.status, Status::NotHolding);
        assert!(!s.enabled, "the switch's value is still honoured");
        // Turning it back on does not make a dead service hold.
        assert_eq!(r.handle.set_enabled(true), Err("keep_awake_stopped"));
        a_few_polls().await;
        assert_eq!(r.fake.held(), 0);
        assert_eq!(r.fake.takes().len(), 1, "nothing re-took");
        assert_eq!(r.state().reason, Reason::Stopped);
    }

    #[tokio::test]
    async fn the_restart_count_resets_after_a_good_evaluation() {
        let timing = Timing {
            max_restarts: 1,
            ..quick()
        };
        let mut r = rig(timing);
        r.wait_holding().await;
        for round in 0..4 {
            let _ = drain_frames(&mut r.rx);
            r.fake.panic_next(FakeOp::Read);
            r.bump();
            next_frame(&mut r.rx, &format!("stopped, round {round}"), |s| {
                s.reason == Reason::Stopped
            })
            .await;
            next_frame(&mut r.rx, &format!("holding again, round {round}"), |s| {
                s.status == Status::Holding
            })
            .await;
        }
        assert_eq!(r.handle.set_enabled(true), Ok(()), "never gave up");
    }

    // ---- guard ----

    #[test]
    fn a_failed_or_panicking_release_keeps_the_token_and_is_retried() {
        let fake = FakePower::new(facts());
        let platform: Arc<dyn PowerPlatform> = Arc::new(fake.clone());
        let guard = Guard::new(platform);
        guard.take(ASSERTION_NAME).unwrap();
        assert_eq!(fake.held(), 1);

        fake.panic_next(FakeOp::Release);
        assert!(guard.release_catching_panic().is_err());
        assert_eq!(fake.held(), 1);
        assert!(guard.is_held());

        fake.fail_next_releases(1);
        assert!(guard.release().is_err());
        assert_eq!(fake.held(), 1);

        assert!(guard.release().is_ok());
        assert_eq!(fake.held(), 0);
        assert!(!guard.is_held());
    }

    #[test]
    fn dropping_the_guard_releases_the_assertion() {
        let fake = FakePower::new(facts());
        let platform: Arc<dyn PowerPlatform> = Arc::new(fake.clone());
        let guard = Guard::new(platform);
        guard.take(ASSERTION_NAME).unwrap();
        assert_eq!(fake.held(), 1);
        drop(guard);
        assert_eq!(fake.held(), 0);
    }

    // ---- a stalled platform call ----

    fn stall_timing() -> Timing {
        Timing {
            facts_timeout: Duration::from_millis(150),
            ..quick()
        }
    }

    #[tokio::test]
    async fn a_stalled_first_read_never_blocks_startup_and_reports_facts_unavailable() {
        let fake = FakePower::new(facts());
        fake.close_reads();
        let started = Instant::now();
        let r = rig_with(fake.clone(), stall_timing());
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "spawn returns promptly while the platform is stuck"
        );
        wait_until("the read started", || fake.reads() == 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let s = r.state();
        assert_eq!(s.reason, Reason::FactsUnavailable);
        assert_eq!(s.status, Status::NotHolding);
        assert_eq!(fake.held(), 0);
        assert_eq!(fake.reads(), 1, "ticks never stack a second read");
        assert_eq!(fake.max_reads_in_flight(), 1);

        fake.open_reads();
        r.wait_holding().await;
        assert_eq!(fake.max_reads_in_flight(), 1);
    }

    #[tokio::test]
    async fn a_stall_releases_a_held_assertion_and_recovers_when_the_platform_answers() {
        let fake = FakePower::new(facts());
        let r = rig_with(fake.clone(), stall_timing());
        r.wait_holding().await;
        wait_until("held", || fake.held() == 1).await;
        let reads_before = fake.reads();

        fake.close_reads();
        r.bump();
        wait_until("facts unavailable", || {
            r.state().reason == Reason::FactsUnavailable
        })
        .await;
        wait_until("released while stalled", || fake.held() == 0).await;
        assert_eq!(r.state().status, Status::NotHolding);

        // Ticks and epoch changes during the stall never start another read.
        for _ in 0..3 {
            r.bump();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(fake.reads(), reads_before + 1);
        assert_eq!(fake.max_reads_in_flight(), 1);

        fake.open_reads();
        r.wait_holding().await;
        wait_until("held again", || fake.held() == 1).await;
        assert_eq!(fake.max_reads_in_flight(), 1);
    }

    // ---- release failure ----

    #[tokio::test]
    async fn a_failed_release_says_it_is_still_holding_and_is_retried() {
        let timing = Timing {
            poll: Duration::from_millis(400),
            ..quick()
        };
        let r = rig(timing);
        r.wait_holding().await;
        r.fake.fail_next_releases(1);
        r.fake.set_facts(PowerFacts {
            lid: Lid::Closed,
            ..facts()
        });
        r.bump();
        wait_until("assertion failed", || {
            r.state().reason == Reason::AssertionFailed
        })
        .await;
        assert_eq!(
            r.state().status,
            Status::Holding,
            "still holding, and says so"
        );
        assert_eq!(r.fake.held(), 1);

        wait_until("retried", || {
            let s = r.state();
            s.status == Status::NotHolding && s.reason == Reason::LidClosed
        })
        .await;
        assert_eq!(r.fake.held(), 0);
    }

    #[tokio::test]
    async fn turning_the_switch_off_ends_released_even_if_a_release_fails() {
        let r = rig(quick());
        r.wait_holding().await;
        r.fake.fail_next_releases(1);
        r.handle.set_enabled(false).unwrap();
        wait_until("released", || r.fake.held() == 0).await;
        wait_until("switched off", || {
            let s = r.state();
            s.status == Status::NotHolding && s.reason == Reason::SwitchedOff
        })
        .await;
    }

    // ---- battery steps ----

    fn on_battery(percent: u8) -> PowerFacts {
        PowerFacts {
            power: Power::Battery,
            battery_percent: Some(percent),
            ..facts()
        }
    }

    /// Re-evaluate once and let the result land.
    async fn re_evaluate(r: &Rig) {
        let before = r.fake.reads();
        r.bump();
        wait_until("re-evaluated", || r.fake.reads() > before).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    #[tokio::test]
    async fn a_draining_battery_publishes_and_logs_only_when_a_step_is_crossed() {
        // The service logs on the async side: this test's own thread.
        let (logged, _guard) = crate::test_log::capture_logs();

        let mut r = rig_with(FakePower::new(on_battery(80)), no_ticks());
        next_frame(&mut r.rx, "first state", |s| {
            s.status == Status::Holding && s.battery_percent == Some(80)
        })
        .await;
        assert!(
            logged.text().contains("keep-awake changed"),
            "the initial change is logged: {}",
            logged.text()
        );
        let after_first = logged.text().len();

        for percent in (51..80).rev() {
            r.fake.set_facts(on_battery(percent));
            re_evaluate(&r).await;
        }
        wait_until("last step reached", || {
            r.state().battery_percent.map(|p| p / 5) == Some(10)
        })
        .await;

        let frames = drain_frames(&mut r.rx);
        assert!(
            (1..=7).contains(&frames.len()),
            "one frame per 5-point step at most, got {}",
            frames.len()
        );
        assert!(
            !logged.text()[after_first..].contains("keep-awake changed"),
            "no INFO line while only the percentage moves: {}",
            &logged.text()[after_first..]
        );
        assert_eq!(r.state().status, Status::Holding);
    }

    #[tokio::test]
    async fn a_battery_percentage_moving_within_a_step_publishes_nothing() {
        let mut r = rig_with(FakePower::new(on_battery(78)), no_ticks());
        next_frame(&mut r.rx, "first state", |s| s.battery_percent == Some(78)).await;
        r.fake.set_facts(on_battery(77));
        re_evaluate(&r).await;
        a_few_polls().await;
        assert!(drain_frames(&mut r.rx).is_empty());
    }
}
