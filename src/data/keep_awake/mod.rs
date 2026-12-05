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
//! One tokio task owns the platform, the held token and the battery latch.
//! It re-evaluates every 30 s and at once on a switch change or a device
//! registry epoch change. An assertion belongs to its process, so a crash or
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

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, info, warn};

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
}

/// A handle to the running service.
#[derive(Clone)]
pub struct KeepAwakeHandle {
    pub state_rx: watch::Receiver<KeepAwakeState>,
    enabled_tx: watch::Sender<bool>,
    cmd_tx: mpsc::UnboundedSender<oneshot::Sender<()>>,
    config_path: PathBuf,
}

impl KeepAwakeHandle {
    /// The config file the Settings switch writes.
    pub fn config_path(&self) -> &std::path::Path {
        &self.config_path
    }

    /// Flip the switch. Turning it off releases at once (no tick needed).
    pub fn set_enabled(&self, enabled: bool) -> Result<(), &'static str> {
        if self.enabled_tx.is_closed() {
            return Err("keep_awake_stopped");
        }
        self.enabled_tx.send_replace(enabled);
        Ok(())
    }

    /// Release the assertion and stop holding for good (shutdown path).
    pub async fn release_now(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(tx).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
        }
    }

    pub fn state(&self) -> KeepAwakeState {
        self.state_rx.borrow().clone()
    }
}

/// Start the service. The first evaluation runs before this returns, so the
/// state is never a placeholder.
pub fn spawn(deps: Deps) -> KeepAwakeHandle {
    let Deps {
        platform,
        enabled,
        config_path,
        paired,
        broadcast_tx,
        epoch_rx,
    } = deps;
    let (enabled_tx, enabled_rx) = watch::channel(enabled);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let initial = KeepAwakeState {
        enabled,
        status: Status::NotHolding,
        reason: Reason::FactsUnavailable,
        power: PowerKind::Unknown,
        battery_percent: None,
    };
    let (state_tx, state_rx) = watch::channel(initial);
    let mut service = Service {
        platform,
        paired,
        token: None,
        latched_low: false,
        take_failing: false,
        state_tx,
        broadcast_tx,
    };
    service.evaluate(enabled);
    tokio::spawn(service.run(enabled_rx, epoch_rx, cmd_rx));
    KeepAwakeHandle {
        state_rx,
        enabled_tx,
        cmd_tx,
        config_path,
    }
}

struct Service {
    platform: Box<dyn PowerPlatform>,
    paired: Box<dyn Fn() -> bool + Send + Sync>,
    token: Option<AssertionToken>,
    latched_low: bool,
    /// A take failed and has been logged; quiet until one succeeds.
    take_failing: bool,
    state_tx: watch::Sender<KeepAwakeState>,
    broadcast_tx: broadcast::Sender<ServerMsg>,
}

impl Service {
    async fn run(
        mut self,
        mut enabled_rx: watch::Receiver<bool>,
        mut epoch_rx: Option<watch::Receiver<u64>>,
        mut cmd_rx: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    ) {
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + POLL, POLL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_wall: DateTime<Utc> = Utc::now();
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    // The monotonic clock stops during sleep; the wall clock
                    // shows a gap after a wake.
                    let now = Utc::now();
                    if (now - last_wall).to_std().is_ok_and(|gap| gap > POLL * 2) {
                        debug!("keep-awake: woke");
                    }
                    last_wall = now;
                }
                r = enabled_rx.changed() => {
                    if r.is_err() {
                        break;
                    }
                }
                _ = async {
                    match epoch_rx.as_mut() {
                        Some(rx) => { let _ = rx.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(ack) => {
                            self.release();
                            let _ = ack.send(());
                            break;
                        }
                        None => break,
                    }
                }
            }
            let enabled = *enabled_rx.borrow();
            self.evaluate(enabled);
        }
    }

    fn release(&mut self) {
        if let Some(token) = self.token.take() {
            self.platform.release(token);
        }
    }

    fn evaluate(&mut self, enabled: bool) {
        let facts = self.platform.read().ok();
        let (lid, external_displays, power, battery_percent) = match facts {
            Some(PowerFacts {
                lid,
                external_displays,
                power,
                battery_percent,
            }) => (lid, external_displays, power, battery_percent),
            None => (decide::Lid::None, None, Power::Unknown, None),
        };
        let decision = decide(&Inputs {
            supported: self.platform.supported(),
            enabled,
            paired: (self.paired)(),
            lid,
            external_displays,
            power,
            battery_percent,
            latched_low: self.latched_low,
        });
        self.latched_low = decision.latched_low;

        let mut reason = decision.reason;
        if decision.hold {
            if self.token.is_none() {
                match self.platform.take(ASSERTION_NAME) {
                    Ok(token) => {
                        self.token = Some(token);
                        self.take_failing = false;
                    }
                    Err(code) => {
                        if !self.take_failing {
                            warn!(io_return = code, "keep-awake: macOS refused the assertion");
                        }
                        self.take_failing = true;
                        reason = Reason::AssertionFailed;
                    }
                }
            }
        } else {
            self.release();
            self.take_failing = false;
        }

        let state = KeepAwakeState {
            enabled,
            status: if self.token.is_some() {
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
        };
        let changed = self.state_tx.send_if_modified(|cur| {
            if *cur == state {
                false
            } else {
                *cur = state.clone();
                true
            }
        });
        if changed {
            info!(
                reason = ?state.reason,
                status = ?state.status,
                power = ?state.power,
                "keep-awake changed"
            );
            let _ = self.broadcast_tx.send(ServerMsg::KeepAwakeState { state });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::decide::Lid;
    use super::platform::{FakePower, NoPower};
    use super::*;

    fn facts() -> PowerFacts {
        PowerFacts {
            lid: Lid::Open,
            external_displays: Some(0),
            power: Power::Mains,
            battery_percent: None,
        }
    }

    struct Rig {
        fake: FakePower,
        handle: KeepAwakeHandle,
        paired: Arc<AtomicBool>,
        rx: broadcast::Receiver<ServerMsg>,
        epoch_tx: watch::Sender<u64>,
    }

    fn rig() -> Rig {
        let fake = FakePower::new(facts());
        let paired = Arc::new(AtomicBool::new(true));
        let (btx, rx) = broadcast::channel(16);
        let (epoch_tx, epoch_rx) = watch::channel(0);
        let p = Arc::clone(&paired);
        let handle = spawn(Deps {
            platform: Box::new(fake.clone()),
            enabled: true,
            config_path: PathBuf::from("/nonexistent/config.toml"),
            paired: Box::new(move || p.load(Ordering::Relaxed)),
            broadcast_tx: btx,
            epoch_rx: Some(epoch_rx),
        });
        Rig {
            fake,
            handle,
            paired,
            rx,
            epoch_tx,
        }
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(1)).await;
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

    #[tokio::test(start_paused = true)]
    async fn takes_once_while_facts_hold_across_ticks() {
        let r = rig();
        assert_eq!(r.handle.state().status, Status::Holding);
        tokio::time::sleep(POLL * 10).await;
        assert_eq!(r.fake.takes(), vec![ASSERTION_NAME.to_owned()]);
        assert_eq!(r.fake.releases(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn turning_the_switch_off_releases_without_a_tick() {
        let r = rig();
        r.handle.set_enabled(false).unwrap();
        settle().await;
        assert_eq!(r.fake.releases(), 1);
        let s = r.handle.state();
        assert_eq!(
            (s.status, s.reason),
            (Status::NotHolding, Reason::SwitchedOff)
        );
        r.handle.set_enabled(true).unwrap();
        settle().await;
        assert_eq!(r.fake.takes().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fact_flip_releases_at_the_next_tick() {
        let r = rig();
        r.fake.set_facts(PowerFacts {
            lid: Lid::Closed,
            ..facts()
        });
        settle().await;
        assert_eq!(r.fake.releases(), 0, "no tick yet");
        tokio::time::sleep(POLL).await;
        assert_eq!(r.fake.releases(), 1);
        assert_eq!(r.handle.state().reason, Reason::LidClosed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_registry_epoch_change_re_evaluates_at_once() {
        let r = rig();
        r.paired.store(false, Ordering::Relaxed);
        r.epoch_tx.send_replace(1);
        settle().await;
        assert_eq!(r.fake.releases(), 1);
        assert_eq!(r.handle.state().reason, Reason::NoDevicePaired);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_take_is_reported_then_retried_on_the_next_tick() {
        let fake = FakePower::new(facts());
        fake.fail_next_takes(1);
        let (btx, _rx) = broadcast::channel(16);
        let handle = spawn(Deps {
            platform: Box::new(fake.clone()),
            enabled: true,
            config_path: PathBuf::new(),
            paired: Box::new(|| true),
            broadcast_tx: btx,
            epoch_rx: None,
        });
        let s = handle.state();
        assert_eq!(
            (s.status, s.reason),
            (Status::NotHolding, Reason::AssertionFailed)
        );
        tokio::time::sleep(POLL + Duration::from_millis(1)).await;
        assert_eq!(handle.state().status, Status::Holding);
        assert_eq!(fake.takes().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn release_now_releases_and_nothing_re_takes() {
        let r = rig();
        r.handle.release_now().await;
        assert_eq!(r.fake.releases(), 1);
        tokio::time::sleep(POLL * 5).await;
        assert_eq!(r.fake.takes().len(), 1);
        assert_eq!(r.fake.releases(), 1);
        assert!(r.handle.set_enabled(true).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn no_power_never_takes_and_reports_unsupported() {
        let (btx, _rx) = broadcast::channel(16);
        let handle = spawn(Deps {
            platform: Box::new(NoPower),
            enabled: true,
            config_path: PathBuf::new(),
            paired: Box::new(|| true),
            broadcast_tx: btx,
            epoch_rx: None,
        });
        // Unreadable facts and unsupported: the reason is the first that applies.
        let s = handle.state();
        assert_eq!(s.status, Status::NotHolding);
        assert_eq!(s.reason, Reason::Unsupported);
    }

    #[tokio::test(start_paused = true)]
    async fn state_is_published_only_on_change() {
        let mut r = rig();
        // The first evaluation ran inside spawn, before `rx` could see it? It
        // subscribed first, so exactly one frame is waiting.
        assert!(matches!(
            r.rx.try_recv(),
            Ok(ServerMsg::KeepAwakeState { .. })
        ));
        tokio::time::sleep(POLL * 5).await;
        assert!(r.rx.try_recv().is_err(), "no change, no frame");
        r.fake.set_facts(PowerFacts {
            power: Power::Battery,
            battery_percent: Some(80),
            ..facts()
        });
        tokio::time::sleep(POLL).await;
        assert!(matches!(
            r.rx.try_recv(),
            Ok(ServerMsg::KeepAwakeState { .. })
        ));
    }
}
