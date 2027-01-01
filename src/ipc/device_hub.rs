//! The primary daemon's device hub: the registry, the open pairings and which
//! devices are connected, behind the verbs the WebSocket listener and the local
//! admin clients use.
//!
//! Nothing here logs a code, a proof or a token.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use super::act::{ActAlert, ActTierChange};
use super::devices::{
    ActGrantError, ConfirmOutcome, DeviceKind, DeviceRegistry, Egress, KindTransport, Level,
    PairRefusedReason, RenameError, RevokeError, RevokedBy, SatelliteAdmin, Secret, TvProfile,
    TvProfileError,
};
use super::pairing::{
    CheckAnswer, PairingTable, RotationClass, RotationRefused, TvDecisionError, TvPoll, TvStarted,
};
use super::peer::PeerTrust;
use super::protocol::{ClientMsg, ServerMsg};
use super::router::Router;
use super::uplink::UplinkRelay;

/// How the hub reaches the rest of the daemon: set once, when the daemon wires
/// the listeners. Empty on a daemon with no device registry.
pub type HubSlot = Arc<HubCell>;

/// What a daemon holds for device administration: on a primary the hub (the
/// registry and pairings); on a satellite the relay that forwards its local
/// clients' admin verbs up the uplink. Never both.
#[derive(Default)]
pub struct HubCell {
    hub: OnceLock<Arc<DeviceHub>>,
    relay: OnceLock<Arc<UplinkRelay>>,
    /// The push engine, on a primary that has `[push]` configured (W13).
    push: OnceLock<Arc<crate::push::PushEngine>>,
    /// Why the engine did not start, when `[push]` was there to start it.
    push_off: OnceLock<crate::push::PushOff>,
    /// The Mac's "Approvals from devices" switch (off until configured on).
    approvals: Arc<super::device_approvals::DeviceApprovalsSwitch>,
    /// The Mac's "Decisions from devices" switch (off until configured on).
    decisions: Arc<super::device_decisions::DeviceDecisionsSwitch>,
    /// The Mac's "Perri from devices" switch (off until configured on).
    perri: Arc<super::device_perri::DevicePerriSwitch>,
    /// The Mac's "New sessions from devices" switch (off until configured on).
    sessions: Arc<super::device_sessions::DeviceSessionsSwitch>,
    /// The Mac app's device-sharing verbs and state (see `sharing_hub`).
    sharing: OnceLock<Arc<super::sharing_hub::SharingHub>>,
    /// Phones' and iPads' performance snapshots: in memory, one per daemon.
    client_diag: Arc<super::client_diag::ClientDiagStore>,
}

impl HubCell {
    /// The client diagnostics ring (`ipc::client_diag`).
    /// The hub's own store once the hub is installed, so the hub's revoke and
    /// unpair paths clear the same ring the readers see.
    pub fn client_diag(&self) -> &Arc<super::client_diag::ClientDiagStore> {
        self.hub
            .get()
            .map_or(&self.client_diag, |h| h.client_diag())
    }

    /// The "Approvals from devices" switch.
    pub fn approvals(&self) -> &Arc<super::device_approvals::DeviceApprovalsSwitch> {
        &self.approvals
    }

    /// The "Decisions from devices" switch.
    pub fn decisions(&self) -> &Arc<super::device_decisions::DeviceDecisionsSwitch> {
        &self.decisions
    }

    /// The "Perri from devices" switch.
    pub fn perri(&self) -> &Arc<super::device_perri::DevicePerriSwitch> {
        &self.perri
    }

    /// The "New sessions from devices" switch.
    pub fn sessions(&self) -> &Arc<super::device_sessions::DeviceSessionsSwitch> {
        &self.sessions
    }

    pub fn sharing(&self) -> Option<&Arc<super::sharing_hub::SharingHub>> {
        self.sharing.get()
    }

    pub fn set_sharing(
        &self,
        sharing: Arc<super::sharing_hub::SharingHub>,
    ) -> Result<(), Arc<super::sharing_hub::SharingHub>> {
        self.sharing.set(sharing)
    }

    pub fn get(&self) -> Option<&Arc<DeviceHub>> {
        self.hub.get()
    }

    pub fn set(&self, hub: Arc<DeviceHub>) -> Result<(), Arc<DeviceHub>> {
        self.hub.set(hub)
    }

    /// Approval cards this satellite's forwarder withheld (a number, never
    /// content); `None` where there is no relay (a primary).
    pub fn cards_withheld(&self) -> Option<u64> {
        self.relay.get().map(|r| r.cards_withheld())
    }

    /// The satellite's admin relay, once its uplink is wired.
    pub fn relay(&self) -> Option<&Arc<UplinkRelay>> {
        self.relay.get()
    }

    pub fn set_relay(&self, relay: Arc<UplinkRelay>) -> Result<(), Arc<UplinkRelay>> {
        self.relay.set(relay)
    }

    /// The push engine, once the daemon starts it.
    pub fn push(&self) -> Option<&Arc<crate::push::PushEngine>> {
        self.push.get()
    }

    /// Why push is off, when the daemon tried to start it and could not.
    pub fn push_off(&self) -> Option<crate::push::PushOff> {
        self.push_off.get().copied()
    }

    pub fn set_push_off(&self, off: crate::push::PushOff) {
        let _ = self.push_off.set(off);
    }

    pub fn set_push(
        &self,
        push: Arc<crate::push::PushEngine>,
    ) -> Result<(), Arc<crate::push::PushEngine>> {
        self.push.set(push)
    }
}

/// See [`DeviceHub::set_admission_gate`].
pub type AdmissionGate =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

pub struct DeviceHub {
    registry: Arc<DeviceRegistry>,
    client_diag: Arc<super::client_diag::ClientDiagStore>,
    pairing: Mutex<PairingTable>,
    /// Live connections per device id.
    conns: Mutex<HashMap<String, usize>>,
    /// The build each connected device reported in its `Hello`, validated;
    /// in memory only, forgotten when its last connection ends. Information
    /// only (see `client_build`).
    client_builds: Mutex<HashMap<String, super::client_build::ClientBuild>>,
    pair_host: String,
    ws_port: u16,
    broadcast: OnceLock<broadcast::Sender<ServerMsg>>,
    /// Who is looking at open PRs (set with the WebSocket listener).
    changes: OnceLock<Arc<super::changes_device::ChangesCell>>,
    socket_ids: AtomicU64,
    /// Which satellites are connected, and the reads routed to them.
    router: Router,
    /// The live connections of each device, so Act state reaches all of them.
    senders: Mutex<HashMap<String, Vec<DeviceSender>>>,
    sender_ids: AtomicU64,
    /// What each connected **personal** satellite last reported accepting:
    /// `(device_id, key_id)` pairs, replaced per report.
    accepted_by_host: Mutex<HashMap<String, HashSet<(String, String)>>>,
    /// Acceptance reports dropped (none is, now that a work satellite takes
    /// acceptances for decisions; kept for the diagnostics' counter).
    report_drops: AtomicU64,
    /// A work host's open decisions in full, in memory only (`work_cards`).
    work_cards: Mutex<super::work_cards::WorkCards>,
    /// Cards from a host that were not held (not a work host, a wrong name,
    /// not in shape). Counted, never described.
    card_drops: AtomicU64,
    /// Names this run of the primary. A satellite's rosters carry this and
    /// its uplink connection's id (see `DeviceHub::send_roster_to`).
    roster_boot: String,
    /// Device actions: the first layer of checks and the forward to a
    /// personal satellite (see `act::primary`).
    act: super::act::primary::ActRouter,
    /// The next roster's sequence. Starts at the boot's wall-clock
    /// milliseconds so it also rises across restarts. The lock makes the
    /// sequence order match the order the registry was read in.
    roster_seq: Mutex<u64>,
    /// The listener's bound address, set once it is bound (`set_bound`): what
    /// the watch address list is built from. Unset: `pair_host` alone.
    bound: OnceLock<std::net::SocketAddr>,
    /// Watch-pairing requests by phone: ids seen (a replayed proof is refused)
    /// and the request times (a rate limit).
    pair_watch: Mutex<PairWatchState>,
    /// The cards this primary itself passed through the wrist rule for a
    /// watch, per open watch attach (by the attach's router key): what a
    /// watch's Allow is checked against before it is forwarded (see
    /// [`Self::wrist_passed`]).
    wrist_passes: Mutex<HashMap<String, WristPasses>>,
    /// The listener's TLS, once the identity is loaded (`ipc::tls`).
    tls: OnceLock<Arc<super::tls::TlsState>>,
    /// Test only: awaited by `run_paired` between the upgrade's token check and
    /// its subscription to registry changes (see [`Self::set_admission_gate`]).
    admission_gate: OnceLock<AdmissionGate>,
    /// `[devices] require_tls`: refuse plaintext from the network (426).
    require_tls: std::sync::atomic::AtomicBool,
    /// `[devices.tv] names_hosts`: satellites an Apple TV shows by name by default.
    tv_names_hosts: Mutex<Vec<String>>,
    /// Tests only: judge a loopback peer as if it came from the network.
    loopback_is_network: std::sync::atomic::AtomicBool,
    /// Token rotation requests per device id (the rate limit), in memory.
    rotate_hits: Mutex<HashMap<String, std::collections::VecDeque<Instant>>>,
}

/// Token rotation requests one device may make in [`ROTATE_WINDOW`].
pub const ROTATE_LIMIT: usize = 5;
pub const ROTATE_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Every reason a token rotation is refused with, in the order the checks run
/// (THE WIRE §5.2; `tests/fixtures/tls/rotate-refusal-reasons.json`).
pub const ROTATE_REFUSALS: [&str; 9] = [
    "tls_required",
    "token_not_current",
    "rate_limited",
    "proof_required",
    "bad_proof",
    "code_invalid",
    "code_expired",
    "issuer_not_secure",
    ROTATE_NOT_PERMITTED,
];

/// A rotation refused for any other reason (record not active, a kind that
/// cannot rotate, a save that failed).
const ROTATE_NOT_PERMITTED: &str = "not_permitted";

/// A device's or satellite's request to rotate its own token, as the
/// connection that carries it knows it.
#[derive(Debug, Clone, Copy)]
pub struct RotateRequest<'a> {
    pub request_id: &'a str,
    pub device_id: &'a str,
    /// `devices::hash_token` of the token this connection was admitted with.
    pub admitted_token_hash: &'a str,
    /// The connection is TLS.
    pub secure: bool,
    /// Never logged, echoed or kept after the check.
    pub code: &'a str,
    pub proof: Option<&'a str>,
}

/// The most card digests one watch attach remembers as passed; the oldest
/// goes first.
const MAX_WRIST_PASSES: usize = 256;

/// What one watch attach was served as Allow-able.
struct WristPasses {
    device_id: String,
    host: String,
    /// `(card id, card digest)`, oldest first.
    cards: std::collections::VecDeque<(String, String)>,
}

#[derive(Default)]
struct PairWatchState {
    seen: HashMap<(String, String), Instant>,
    hits: HashMap<String, std::collections::VecDeque<Instant>>,
    /// Refusals written to Device activity, per phone: bounded so a copied
    /// token sending bad requests cannot push other lines out of the log.
    logged_refusals: HashMap<String, std::collections::VecDeque<Instant>>,
}

/// Watch-pairing requests one phone may make a minute.
const PAIR_WATCH_PER_MINUTE: usize = 6;
/// How long a used proof id is remembered (more than twice its 60 s life).
const PAIR_WATCH_SEEN_TTL: Duration = Duration::from_secs(150);

/// A watch that redeemed its code over HTTP. The token is the response's only
/// appearance and never printed (`Secret`).
pub struct WatchPaired {
    pub device_id: String,
    pub token: Secret,
    pub name: String,
}

/// One live connection of a device: an id (for removal) and where to write.
type DeviceSender = (u64, mpsc::UnboundedSender<ServerMsg>);

/// Keeps a device connection's sender in the hub's table; dropping it removes it.
pub struct SenderGuard {
    hub: Arc<DeviceHub>,
    device_id: String,
    id: u64,
}

impl Drop for SenderGuard {
    fn drop(&mut self) {
        let mut senders = self.hub.senders.lock().unwrap();
        if let Some(list) = senders.get_mut(&self.device_id) {
            list.retain(|(id, _)| *id != self.id);
            if list.is_empty() {
                senders.remove(&self.device_id);
            }
        }
    }
}

/// Holds a device's connection open in the hub's table; dropping it records
/// the disconnect.
pub struct ConnGuard {
    hub: Arc<DeviceHub>,
    device_id: String,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        {
            let mut conns = self.hub.conns.lock().unwrap();
            if let Some(n) = conns.get_mut(&self.device_id) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    conns.remove(&self.device_id);
                    self.hub
                        .client_builds
                        .lock()
                        .unwrap()
                        .remove(&self.device_id);
                }
            }
        }
        self.hub.registry.touch(&self.device_id);
        self.hub.broadcast_devices();
    }
}

/// What the dispatcher did with a verb.
#[derive(Debug, PartialEq, Eq)]
pub enum Dispatched {
    /// Not a device verb for this peer: carry on to the normal path.
    NotHandled,
    /// Answered (or refused) here.
    Handled,
    /// The device removed its own pairing: tell it, then close.
    Unpaired,
}

impl DeviceHub {
    pub fn new(
        registry: Arc<DeviceRegistry>,
        pairing_ttl: Duration,
        pair_host: String,
        ws_port: u16,
    ) -> Arc<Self> {
        let activity_path = std::env::var_os(super::act::activity_log::ACTIVITY_PATH_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                registry
                    .path()
                    .parent()
                    .map(|d| d.join("device-activity.jsonl"))
                    .unwrap_or_else(super::act::activity_log::default_path)
            });
        let act = super::act::primary::ActRouter::new(
            Arc::new(super::act::clock::ActClock::default()),
            Arc::new(super::act::activity_log::ActivityLog::open(activity_path)),
        );
        Arc::new(Self {
            client_diag: Arc::default(),
            act,
            registry,
            pairing: Mutex::new(PairingTable::new(pairing_ttl)),
            conns: Mutex::new(HashMap::new()),
            client_builds: Mutex::new(HashMap::new()),
            pair_host,
            ws_port,
            broadcast: OnceLock::new(),
            socket_ids: AtomicU64::new(1),
            router: Router::new(),
            changes: OnceLock::new(),
            senders: Mutex::new(HashMap::new()),
            sender_ids: AtomicU64::new(1),
            accepted_by_host: Mutex::new(HashMap::new()),
            report_drops: AtomicU64::new(0),
            work_cards: Mutex::new(super::work_cards::WorkCards::default()),
            card_drops: AtomicU64::new(0),
            roster_boot: super::devices::random_token()[..16].to_string(),
            roster_seq: Mutex::new(Utc::now().timestamp_millis().max(0) as u64),
            bound: OnceLock::new(),
            pair_watch: Mutex::new(PairWatchState::default()),
            wrist_passes: Mutex::new(HashMap::new()),
            tls: OnceLock::new(),
            admission_gate: OnceLock::new(),
            require_tls: std::sync::atomic::AtomicBool::new(false),
            tv_names_hosts: Mutex::default(),
            loopback_is_network: std::sync::atomic::AtomicBool::new(false),
            rotate_hits: Mutex::new(HashMap::new()),
        })
    }

    /// Serve TLS on the listener with this identity (the first call wins).
    /// Test only: make every paired connection wait on `gate` after the
    /// upgrade admitted its token and before it subscribes to registry changes,
    /// so a test can change the registry in exactly that window. The first call
    /// wins.
    #[doc(hidden)]
    pub fn set_admission_gate(&self, gate: AdmissionGate) {
        let _ = self.admission_gate.set(gate);
    }

    /// Wait for the test gate, if one is set.
    pub(super) async fn admission_gate(&self) {
        if let Some(gate) = self.admission_gate.get() {
            gate().await;
        }
    }

    pub fn set_tls(&self, state: Arc<super::tls::TlsState>) {
        let _ = self.tls.set(state);
    }

    /// The listener's TLS, when the identity is loaded.
    pub fn tls(&self) -> Option<Arc<super::tls::TlsState>> {
        self.tls.get().cloned()
    }

    /// `[devices] require_tls`: refuse plaintext from the network with 426.
    pub fn set_require_tls(&self, on: bool) {
        self.require_tls.store(on, Ordering::SeqCst);
    }

    /// `[devices.tv] names_hosts`, read once at startup.
    pub fn set_tv_names_hosts(&self, hosts: Vec<String>) {
        *self.tv_names_hosts.lock().unwrap() = hosts;
    }

    pub fn tv_names_hosts(&self) -> Vec<String> {
        self.tv_names_hosts.lock().unwrap().clone()
    }

    pub fn require_tls(&self) -> bool {
        self.require_tls.load(Ordering::SeqCst)
    }

    /// Tests only: treat a loopback peer as a network one, so the refusal of
    /// plaintext under `require_tls` can be seen from 127.0.0.1.
    #[cfg(feature = "test-support")]
    pub fn treat_loopback_as_network(&self) {
        self.loopback_is_network.store(true, Ordering::SeqCst);
    }

    /// Must a plaintext connection from `ip` be refused (426)? Only with
    /// `require_tls` on, and never from loopback (`127.0.0.0/8`, `::1`).
    pub fn refuses_plaintext_from(&self, ip: std::net::IpAddr) -> bool {
        let loopback = match ip {
            std::net::IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map_or(v6.is_loopback(), |v4| v4.is_loopback()),
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
        };
        self.require_tls() && (!loopback || self.loopback_is_network.load(Ordering::SeqCst))
    }

    /// The pin (`sha256/…`) of the loaded identity.
    pub fn tls_pin(&self) -> Option<String> {
        self.tls.get().map(|t| t.identity().pin().to_string())
    }

    /// The pairing link: `fp=` carries the pin (without `sha256/`) when the
    /// identity is loaded; `v` stays 1 (older apps ignore unknown keys).
    fn pair_link(&self, code: &str) -> (String, Option<String>) {
        let mut url = format!(
            "nostromo://pair?v=1&host={}&port={}&code={}",
            self.pair_host, self.ws_port, code
        );
        let identity = self.tls.get().map(|t| t.identity());
        if let Some(id) = &identity {
            let fp = id.pin().trim_start_matches("sha256/");
            url.push_str(&format!("&fp={fp}"));
        }
        (url, identity.map(|id| id.fingerprint().to_string()))
    }

    /// Record that the watch attach `conn_key` (of `device_id` to `host`) was
    /// served these cards as Allow-able, each having passed
    /// [`card_fits_a_wrist`](crate::approvals::device::card_fits_a_wrist) here.
    /// Kept until [`Self::forget_wrist_passes`] (the attach's lease ends).
    pub fn note_wrist_passes(
        &self,
        conn_key: &str,
        device_id: &str,
        host: &str,
        passed: Vec<(String, String)>,
    ) {
        if passed.is_empty() {
            return;
        }
        let mut all = self.wrist_passes.lock().unwrap();
        let entry = all
            .entry(conn_key.to_string())
            .or_insert_with(|| WristPasses {
                device_id: device_id.to_string(),
                host: host.to_string(),
                cards: Default::default(),
            });
        for card in passed {
            if entry.cards.contains(&card) {
                continue;
            }
            if entry.cards.len() >= MAX_WRIST_PASSES {
                entry.cards.pop_front();
            }
            entry.cards.push_back(card);
        }
    }

    /// The watch attach `conn_key` is closed: nothing it was served may be
    /// Allowed any more.
    pub fn forget_wrist_passes(&self, conn_key: &str) {
        self.wrist_passes.lock().unwrap().remove(conn_key);
    }

    /// Did one of `device_id`'s open attaches to `host` serve it the card
    /// `card_id` with `card_digest` as Allow-able?
    pub fn wrist_passed(
        &self,
        device_id: &str,
        host: &str,
        card_id: &str,
        card_digest: &str,
    ) -> bool {
        self.wrist_passes.lock().unwrap().values().any(|p| {
            p.device_id == device_id
                && p.host == host
                && p.cards
                    .iter()
                    .any(|(id, digest)| id == card_id && digest == card_digest)
        })
    }

    /// Record the listener's bound address (the first call wins).
    pub fn set_bound(&self, bound: std::net::SocketAddr) {
        let _ = self.bound.set(bound);
    }

    /// The port devices are told to connect to.
    pub fn ws_port(&self) -> u16 {
        self.ws_port
    }

    /// What a watch should try, in order (see `watch_http::watch_addresses`).
    pub fn watch_addresses(&self) -> Vec<String> {
        super::watch_http::watch_addresses(
            &self.pair_host,
            self.bound.get().map(|b| b.ip()),
            &super::watch_http::interface_ips(),
        )
    }

    /// Redeem a code over the HTTP watch path: the device is **always** a
    /// watch. The issuer (the phone's connection, or the Mac that started an
    /// unlocked code) is told `device_pair_outcome` with `kind: "watch"`.
    /// `secure`: the request arrived over TLS (the token is then secured).
    pub fn pair_watch_http(
        &self,
        code: &str,
        secure: bool,
    ) -> Result<WatchPaired, PairRefusedReason> {
        let taken = self
            .pairing
            .lock()
            .unwrap()
            .take_watch(code, Instant::now())?;
        let redeemed = match self.registry.redeem_watch(taken.watch_for(), secure) {
            Ok(r) => r,
            Err(e) => {
                warn!("could not save a new device: {e:#}");
                taken.notify_failed();
                return Err(PairRefusedReason::Invalid);
            }
        };
        taken.notify_paired(&redeemed.name, false);
        if let Some(phone) = taken.watch_for() {
            self.log_watch_activity(phone, "", super::act::ActivityKind::AddedWatch, None);
        }
        info!(device = %redeemed.device_id, kind = ?DeviceKind::Watch, "device paired");
        self.broadcast_devices();
        Ok(WatchPaired {
            device_id: redeemed.device_id,
            token: Secret(redeemed.token),
            name: redeemed.name,
        })
    }

    // ── Apple TV pairing ──────────────────────────────────────────────────────

    /// A TV asks to pair (`POST /v1/tv/pair/start`): open a request that only
    /// a local admin client on this primary can approve, by its code. `name`
    /// is already cleaned. `Err(secs)`: too many are open; retry after.
    pub fn tv_pair_start(self: &Arc<Self>, name: &str) -> Result<TvStarted, u64> {
        let started = self.pairing.lock().unwrap().start_tv(name, Instant::now());
        if started.is_ok() {
            info!("an Apple TV asked to pair");
            self.schedule_expiry();
            self.notify_tv_requests_changed();
        }
        started
    }

    /// The TV's poll. A decided request is handed over once.
    /// `secure`: the poll arrived over TLS, which is how the token travels.
    pub fn tv_pair_poll(&self, request_id: &str, poll_secret: &str, secure: bool) -> TvPoll {
        let answer = self
            .pairing
            .lock()
            .unwrap()
            .poll_tv(request_id, poll_secret, Instant::now());
        if let TvPoll::Approved { device_id, .. } = &answer {
            self.registry.set_token_secured(device_id, secure);
        }
        self.notify_tv_requests_changed();
        answer
    }

    /// Tell the local admin clients to re-ask for the open TV requests, when
    /// one opened, closed or expired since they last were told.
    fn notify_tv_requests_changed(&self) {
        let (changed, orphans) = {
            let mut table = self.pairing.lock().unwrap();
            (table.take_tv_changed(), table.take_tv_orphans())
        };
        // An approved request that expired before the TV took its token left a
        // record nobody holds the token of: it ends with the request.
        for id in orphans {
            self.revoke_uncollected_tv(&id);
        }
        if changed {
            if let Some(tx) = self.broadcast.get() {
                let _ = tx.send(ServerMsg::DeviceTvRequestsChanged {});
            }
        }
    }

    fn tv_requests_msg(&self, request_id: &str) -> ServerMsg {
        let pending = self.pairing.lock().unwrap().tv_requests(Instant::now());
        self.notify_tv_requests_changed();
        ServerMsg::DeviceTvRequestsResp {
            request_id: request_id.to_string(),
            requests: pending
                .into_iter()
                .map(|p| super::protocol::TvRequestInfo {
                    pairing_id: p.pairing_id,
                    name: p.name,
                    expires_at_ms: p.expires_at_ms,
                })
                .collect(),
        }
    }

    /// Approve (`approve`) or deny the TV request `code` opens: the verb of a
    /// local admin client. Never logs the code.
    fn tv_decide(&self, request_id: &str, code: &str, approve: bool) -> ServerMsg {
        let now = Instant::now();
        let result = {
            let mut table = self.pairing.lock().unwrap();
            if approve {
                table
                    .approve_tv(code, now, |name| {
                        match self.registry.redeem_tv(name, false) {
                            Ok(r) => Some((r.device_id, r.token)),
                            Err(e) => {
                                warn!("could not save a new device: {e:#}");
                                None
                            }
                        }
                    })
                    .map(|(id, name)| (Some(id), name))
            } else {
                table.deny_tv(code, now).map(|name| (None, name))
            }
        };
        self.notify_tv_requests_changed();
        match result {
            Ok((device_id, name)) => {
                if let Some(id) = &device_id {
                    info!(device = %id, kind = ?DeviceKind::AppleTv, "device paired");
                    self.broadcast_devices();
                } else {
                    info!("an Apple TV request was denied");
                }
                ServerMsg::DeviceTvApproveResp {
                    request_id: request_id.to_string(),
                    ok: true,
                    device_id,
                    name: Some(name),
                    error: None,
                }
            }
            Err(e) => ServerMsg::DeviceTvApproveResp {
                request_id: request_id.to_string(),
                ok: false,
                device_id: None,
                name: None,
                error: Some(TvDecisionError::as_str(e).to_string()),
            },
        }
    }

    // ── Apple TV profile (T7) ─────────────────────────────────────────────────

    /// Set the level an Apple TV shows a host or one focus (the verb of a local
    /// admin client). The one validation: the device is an active Apple TV, the
    /// host is this primary or an enrolled satellite (clearing needs only a
    /// well-formed label, so a stale override can always be removed), and a tag
    /// is well formed. It need not name a focus that exists now.
    fn tv_set_level(
        &self,
        request_id: &str,
        device: &str,
        host: &str,
        tag: Option<&str>,
        level: Option<Level>,
    ) -> ServerMsg {
        let (_, current) = match self.registry.tv_profile_of(device) {
            Ok(found) => found,
            Err(e) => return admin_error(request_id, tv_profile_reason(e)),
        };
        let well_formed = crate::push::vocab::host_label(host) == host
            && tag.is_none_or(crate::mother::notices::peer_traffic::valid_tag);
        // An override left on a host that is gone may always be cleared.
        let known = self.tv_hosts().iter().any(|(h, _)| h == host)
            || (level.is_none()
                && (current.hosts.contains_key(host)
                    || current
                        .focuses
                        .keys()
                        .any(|k| k.split_once('/').is_some_and(|(h, _)| h == host))));
        if !well_formed || !known {
            return admin_error(request_id, "invalid");
        }
        match self
            .registry
            .edit_tv_profile(device, |p| p.set_level(host, tag, level))
        {
            Ok((id, profile)) => {
                info!(device = %id, "an Apple TV's profile changed");
                self.tv_profile_resp(request_id, id, &profile)
            }
            Err(e) => admin_error(request_id, tv_profile_reason(e)),
        }
    }

    fn tv_profile_msg(&self, request_id: &str, device: &str) -> ServerMsg {
        match self.registry.tv_profile_of(device) {
            Ok((id, profile)) => self.tv_profile_resp(request_id, id, &profile),
            Err(e) => admin_error(request_id, tv_profile_reason(e)),
        }
    }

    /// Every host a TV may be given a level for: this primary first, then the
    /// enrolled satellites. `true` marks the primary.
    fn tv_hosts(&self) -> Vec<(String, bool)> {
        let primary = super::chat_safe::local_host().to_string();
        let mut hosts = vec![(primary.clone(), true)];
        let mut satellites: Vec<String> = self
            .registry
            .satellite_last_seen()
            .into_iter()
            .map(|s| crate::push::vocab::host_label(&s.host).to_string())
            .filter(|h| *h != primary)
            .collect();
        satellites.sort();
        satellites.dedup();
        hosts.extend(satellites.into_iter().map(|h| (h, false)));
        hosts
    }

    /// The profile as the operator reads it: every known host (and any host
    /// with an override) at the level the wall shows it, then the focus overrides.
    fn tv_profile_resp(
        &self,
        request_id: &str,
        device_id: String,
        profile: &TvProfile,
    ) -> ServerMsg {
        let names_hosts = self.tv_names_hosts();
        let mut hosts = self.tv_hosts();
        for h in profile.hosts.keys() {
            if !hosts.iter().any(|(known, _)| known == h) {
                hosts.push((h.clone(), false));
            }
        }
        ServerMsg::DeviceTvProfileResp {
            request_id: request_id.to_string(),
            device: device_id,
            hosts: hosts
                .into_iter()
                .map(|(host, is_primary)| {
                    let set = profile.hosts.get(&host).copied();
                    super::protocol::TvHostLevel {
                        level: set.unwrap_or_else(|| {
                            super::tv_wall::default_level(&host, is_primary, &names_hosts)
                        }),
                        default: set.is_none(),
                        host,
                    }
                })
                .collect(),
            focuses: profile
                .focuses
                .iter()
                .filter_map(|(key, level)| {
                    let (host, tag) = key.split_once('/')?;
                    Some(super::protocol::TvFocusLevel {
                        host: host.to_string(),
                        tag: tag.to_string(),
                        level: *level,
                    })
                })
                .collect(),
        }
    }

    pub fn registry(&self) -> &Arc<DeviceRegistry> {
        &self.registry
    }

    /// The client diagnostics ring (`ipc::client_diag`); purged of a device
    /// when it is revoked or unpairs.
    pub fn client_diag(&self) -> &Arc<super::client_diag::ClientDiagStore> {
        &self.client_diag
    }

    /// A bearer token presented to the listener (see
    /// `DeviceRegistry::present`); a change the devices list shows is
    /// broadcast.
    pub fn present_token(
        &self,
        token: &str,
        secure: bool,
        peer: Option<std::net::IpAddr>,
    ) -> super::devices::TokenCheck {
        let presented = self.registry.present(token, Utc::now(), secure, peer);
        if presented.changed {
            self.broadcast_devices();
        }
        presented.check
    }

    /// The host table and routed-request table for satellite uplinks.
    pub fn router(&self) -> &Router {
        &self.router
    }

    /// Where `Devices` and `Hosts` frames are broadcast. The first call wins.
    pub fn set_broadcast(&self, tx: broadcast::Sender<ServerMsg>) {
        self.router.set_broadcast(tx.clone());
        let _ = self.broadcast.set(tx);
    }

    pub fn is_connected(&self, device_id: &str) -> bool {
        self.conns.lock().unwrap().contains_key(device_id)
    }

    /// A fresh id for a pairing-only socket (see `PairingTable::check_from`).
    pub fn next_socket_id(&self) -> u64 {
        self.socket_ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Record an authenticated connection of `device_id`, unless it already
    /// has `max` sockets open.
    pub fn try_connected(self: &Arc<Self>, device_id: &str, max: usize) -> Option<ConnGuard> {
        self.try_connected_over(device_id, max, None)
    }

    /// [`Self::try_connected`], recording how the connection arrived
    /// (`last_transport`, over TLS when `secure`) once it is admitted under
    /// the cap and before the connect's touch writes it with `last_seen_at`.
    /// A connection refused at the cap records nothing.
    pub fn try_connected_over(
        self: &Arc<Self>,
        device_id: &str,
        max: usize,
        secure: Option<bool>,
    ) -> Option<ConnGuard> {
        {
            let mut conns = self.conns.lock().unwrap();
            let n = conns.entry(device_id.to_string()).or_insert(0);
            if *n >= max {
                return None;
            }
            *n += 1;
        }
        if let Some(secure) = secure {
            self.registry
                .note_transport(device_id, super::devices::LastTransport::of(secure));
        }
        Some(self.connected_guard(device_id))
    }

    /// Record an authenticated connection of `device_id` (no limit).
    pub fn connected(self: &Arc<Self>, device_id: &str) -> ConnGuard {
        *self
            .conns
            .lock()
            .unwrap()
            .entry(device_id.to_string())
            .or_insert(0) += 1;
        self.connected_guard(device_id)
    }

    fn connected_guard(self: &Arc<Self>, device_id: &str) -> ConnGuard {
        self.registry.touch(device_id);
        self.broadcast_devices();
        ConnGuard {
            hub: Arc::clone(self),
            device_id: device_id.to_string(),
        }
    }

    fn devices_msg(&self) -> ServerMsg {
        let conns = self.conns.lock().unwrap();
        let (mut devices, mut hosts) = self.registry.summaries(|id| conns.contains_key(id));
        let builds = self.client_builds.lock().unwrap();
        for d in devices.iter_mut().chain(hosts.iter_mut()) {
            d.client_build = d.connected.then(|| builds.get(&d.id).cloned()).flatten();
        }
        ServerMsg::Devices { devices, hosts }
    }

    /// Remember the build `device_id` said it is in its `Hello` (already
    /// validated by the decoder); `None` forgets an earlier one.
    pub fn note_client_build(
        &self,
        device_id: &str,
        build: Option<super::client_build::ClientBuild>,
    ) {
        let mut builds = self.client_builds.lock().unwrap();
        let before = match &build {
            Some(b) => builds.insert(device_id.to_string(), b.clone()),
            None => builds.remove(device_id),
        };
        drop(builds);
        // A Hello that changes nothing (most do: an older app reports none)
        // sends no extra `devices` frame.
        if before != build {
            self.broadcast_devices();
        }
    }

    /// The build a connected device reported, if it did.
    pub fn client_build_of(&self, device_id: &str) -> Option<super::client_build::ClientBuild> {
        self.client_builds.lock().unwrap().get(device_id).cloned()
    }

    pub fn broadcast_devices(&self) {
        if let Some(tx) = self.broadcast.get() {
            let _ = tx.send(self.devices_msg());
        }
    }

    // ── device side ───────────────────────────────────────────────────────────

    /// Answer a `PairCheck`. Never uses the code up.
    pub fn pair_check(&self, socket: u64, code: &str, proof: Option<&str>) -> ServerMsg {
        let answer = self.pairing.lock().unwrap().check_from(
            socket,
            code,
            proof,
            |challenge, code, proof| self.registry.match_proof(challenge, code, proof),
            Instant::now(),
        );
        match answer {
            CheckAnswer::Offer {
                name_hint,
                challenge,
                knows_device,
            } => ServerMsg::PairOffer {
                name_hint,
                server_id: self.registry.server_id(),
                challenge,
                knows_device,
            },
            CheckAnswer::Refused(reason) => ServerMsg::PairRefused { reason },
        }
    }

    /// Redeem a code: the one thing that uses it up. `secure`: the pairing
    /// socket is TLS (the new token is then secured).
    pub fn pair(
        &self,
        socket: u64,
        code: &str,
        name: &str,
        kind: DeviceKind,
        replace: bool,
        secure: bool,
    ) -> ServerMsg {
        let taken =
            self.pairing
                .lock()
                .unwrap()
                .take_from(socket, code, kind, replace, Instant::now());
        let taken = match taken {
            Ok(t) => t,
            Err(reason) => return ServerMsg::PairRefused { reason },
        };
        // A satellite is named for its host; a phone proposes its own name.
        let proposed = if kind.is_satellite() {
            taken.name_hint.as_deref().unwrap_or(name)
        } else {
            name
        };
        let redeemed = match self.registry.redeem_with_transport(
            proposed,
            kind,
            taken.admin,
            taken.egress,
            taken.matched_device.as_deref(),
            secure,
        ) {
            Ok(r) => r,
            Err(e) => {
                warn!("could not save a new device: {e:#}");
                // The issuer must not wait for ever on a code that is gone.
                taken.notify_failed();
                return ServerMsg::PairRefused {
                    reason: PairRefusedReason::Invalid,
                };
            }
        };
        // A re-pair revokes the old record, and its Act with it: tell the satellites.
        if let (true, Some(old)) = (redeemed.replaced, taken.matched_device.as_deref()) {
            self.act_changed(old, None);
            self.client_diag().forget(old);
        }
        taken.notify_paired(&redeemed.name, redeemed.replaced);
        info!(device = %redeemed.device_id, kind = ?kind, replaced = redeemed.replaced, "device paired");
        self.broadcast_devices();
        ServerMsg::Paired {
            device_id: redeemed.device_id,
            token: Secret(redeemed.token),
            name: redeemed.name,
            server_id: self.registry.server_id(),
            replaced: redeemed.replaced,
        }
    }

    /// End the record an approval minted for a TV that never collected its
    /// token (the request expired, or the answer could not be written).
    pub fn revoke_uncollected_tv(&self, device_id: &str) {
        let revoked = self.registry.revoke(device_id, RevokedBy::System);
        self.client_diag().forget(device_id);
        match revoked {
            Ok(_) => {
                info!(device = %device_id, "an Apple TV approval was never collected; its record was revoked");
                self.broadcast_devices();
            }
            Err(e) => warn!(device = %device_id, "uncollected Apple TV record not revoked: {e:?}"),
        }
    }

    /// An authenticated device removes its own record.
    pub fn unpair_self(&self, device_id: &str) {
        let revoked = self.registry.revoke(device_id, RevokedBy::Device);
        self.client_diag().forget(device_id);
        self.act_changed(device_id, None);
        self.end_looks(device_id);
        match revoked {
            Ok(_) => {
                info!(device = %device_id, "device unpaired itself");
                self.broadcast_devices();
            }
            Err(e) => warn!(device = %device_id, "device unpair failed: {e:?}"),
        }
    }

    /// A device's or satellite's own token rotation (THE WIRE §5): a
    /// re-authentication that keeps the record. The checks run in order and
    /// the first that fails answers, with nothing changed on disk:
    /// TLS; the connection's token is still current; the rate limit; on a
    /// record holding an Act grant, a proof by its Act key (before the code,
    /// so a bad proof never uses one up); a fresh pairing code of the
    /// record's class; from a secure issuer. On success the code is used up,
    /// its issuer is told `secured`, and the record gets a pending token
    /// (promoted at its first use over TLS). The answer goes to the asking
    /// connection only; neither the code nor the token is ever logged.
    pub fn rotate_token_at(
        &self,
        req: &RotateRequest<'_>,
        now: Instant,
        wall: DateTime<Utc>,
    ) -> ServerMsg {
        let outcome = self.rotate_checked(req, now, wall);
        let reason = match &outcome {
            Ok(_) => "secured",
            Err(reason) => reason,
        };
        info!(device = %req.device_id, outcome = reason, "device token rotation");
        match outcome {
            Ok(token) => ServerMsg::DeviceTokenRotated {
                request_id: req.request_id.to_string(),
                token: Secret(token),
            },
            Err(reason) => admin_error(req.request_id, reason),
        }
    }

    fn rotate_checked(
        &self,
        req: &RotateRequest<'_>,
        now: Instant,
        wall: DateTime<Utc>,
    ) -> Result<String, &'static str> {
        if !req.secure {
            return Err("tls_required");
        }
        if !self
            .registry
            .is_current_token(req.device_id, req.admitted_token_hash)
        {
            return Err("token_not_current");
        }
        if !self.rotate_allowed(req.device_id, now) {
            return Err("rate_limited");
        }
        let subject = self
            .registry
            .rotation_subject(req.device_id)
            .ok_or(ROTATE_NOT_PERMITTED)?;
        let class = if subject.kind.is_phone_or_ipad() {
            RotationClass::Phone
        } else if subject.kind.is_satellite() {
            RotationClass::Satellite {
                name: &subject.name,
            }
        } else {
            return Err(ROTATE_NOT_PERMITTED);
        };
        if let Some(key) = &subject.act_key {
            let proof = req.proof.ok_or("proof_required")?;
            let pin = self.tls_pin().ok_or("bad_proof")?;
            let signed = super::act::proof::rotate_bytes(req.device_id, req.request_id, &pin);
            let verified = match (key, signed) {
                (Some(key), Ok(bytes)) => super::act::proof::verify(key, &bytes, proof),
                _ => false,
            };
            if !verified {
                return Err("bad_proof");
            }
        }
        let taken = self
            .pairing
            .lock()
            .unwrap()
            .take_for_rotation(req.code, class, now)
            .map_err(|refused| match refused {
                RotationRefused::Invalid => "code_invalid",
                RotationRefused::Expired => "code_expired",
                RotationRefused::IssuerNotSecure => "issuer_not_secure",
            })?;
        match self.registry.rotate_token_at(req.device_id, wall) {
            Ok(token) => {
                taken.notify_secured(&subject.name, subject.kind);
                // `old_token_seen_at` was cleared.
                self.broadcast_devices();
                Ok(token)
            }
            Err(e) => {
                warn!(device = %req.device_id, "could not save a token rotation: {e:#}");
                taken.notify_failed();
                Err(ROTATE_NOT_PERMITTED)
            }
        }
    }

    /// Count a rotation request of `device_id` at `now`: false when it already
    /// made [`ROTATE_LIMIT`] in the last [`ROTATE_WINDOW`] (not counted then).
    fn rotate_allowed(&self, device_id: &str, now: Instant) -> bool {
        let mut hits = self.rotate_hits.lock().unwrap();
        hits.retain(|_, q| {
            while q
                .front()
                .is_some_and(|t| now.saturating_duration_since(*t) >= ROTATE_WINDOW)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = hits.entry(device_id.to_string()).or_default();
        if q.len() >= ROTATE_LIMIT {
            return false;
        }
        q.push_back(now);
        true
    }

    // ── admin side ────────────────────────────────────────────────────────────

    /// Cancel every pairing a connection owns. Called when it goes away.
    pub fn drop_connection(&self, conn_key: &str) {
        self.pairing.lock().unwrap().drop_connection(conn_key);
        if let Some(changes) = self.changes.get() {
            changes.drop_holder(conn_key);
        }
    }

    /// A device that was removed is no longer looking, even while its socket
    /// is still closing.
    fn end_looks(&self, device_id: &str) {
        if let Some(changes) = self.changes.get() {
            changes.drop_device(device_id);
        }
    }

    pub(crate) fn set_changes(&self, changes: Arc<super::changes_device::ChangesCell>) {
        let _ = self.changes.set(changes);
    }

    /// [`Self::dispatch_on`] for a connection that is not TLS.
    pub fn dispatch(
        self: &Arc<Self>,
        msg: &ClientMsg,
        trust: PeerTrust,
        ws_device: Option<&str>,
        conn_key: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) -> Dispatched {
        self.dispatch_on(msg, trust, ws_device, false, None, conn_key, reply)
    }

    /// Run a device-admin, `DeviceUnpairSelf` or `DeviceRotateToken` verb for
    /// this connection. Admin verbs are for local peers only; a network peer's
    /// is left for the normal refusal path. `secure`: the connection arrived
    /// over TLS. `admitted_token`: the hash of the token a WebSocket
    /// connection was admitted with.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_on(
        self: &Arc<Self>,
        msg: &ClientMsg,
        trust: PeerTrust,
        ws_device: Option<&str>,
        secure: bool,
        admitted_token: Option<&str>,
        conn_key: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) -> Dispatched {
        // A device's or a satellite's own token, never another's.
        if let ClientMsg::DeviceRotateToken {
            request_id,
            code,
            proof,
        } = msg
        {
            return match (trust, ws_device) {
                (PeerTrust::Paired | PeerTrust::Satellite { .. }, Some(id)) => {
                    let req = RotateRequest {
                        request_id,
                        device_id: id,
                        admitted_token_hash: admitted_token.unwrap_or_default(),
                        secure,
                        code,
                        proof: proof.as_deref(),
                    };
                    let _ = reply.send(self.rotate_token_at(&req, Instant::now(), Utc::now()));
                    Dispatched::Handled
                }
                _ => Dispatched::NotHandled,
            };
        }
        if matches!(msg, ClientMsg::DeviceUnpairSelf) {
            return match (trust, ws_device) {
                (PeerTrust::Paired, Some(id)) => {
                    self.unpair_self(id);
                    Dispatched::Unpaired
                }
                _ => Dispatched::NotHandled,
            };
        }
        // A paired iPhone or iPad looking at open PRs, at either tier.
        if let ClientMsg::ChangesWatch { visible, refresh } = *msg {
            let (PeerTrust::Paired, Some(id)) = (trust, ws_device) else {
                return Dispatched::NotHandled;
            };
            let sees = self
                .registry
                .active_kind_of(id)
                .is_some_and(|k| k.rules().may_see_changes);
            if let (true, Some(changes)) = (sees, self.changes.get()) {
                changes.leases().watch(conn_key, Some(id), visible, refresh);
            }
            return Dispatched::Handled;
        }
        if let PeerTrust::Satellite { admin } = trust {
            return self.dispatch_satellite(msg, admin, ws_device, secure, conn_key, reply);
        }
        if trust.is_network() {
            return Dispatched::NotHandled;
        }
        // The verb and the peer's trust, never a code or a token.
        let verb = match msg {
            ClientMsg::DevicePairStart { .. } => "device_pair_start",
            ClientMsg::DevicePairCancel { .. } => "device_pair_cancel",
            ClientMsg::DeviceList { .. } => "device_list",
            ClientMsg::DeviceRevoke { .. } => "device_revoke",
            ClientMsg::DeviceSetAdmin { .. } => "device_set_admin",
            ClientMsg::DeviceRename { .. } => "device_rename",
            ClientMsg::DeviceSetTier { .. } => "device_set_tier",
            ClientMsg::DeviceTvRequests { .. } => "device_tv_requests",
            ClientMsg::DeviceTvApprove { .. } => "device_tv_approve",
            ClientMsg::DeviceTvDeny { .. } => "device_tv_deny",
            ClientMsg::DeviceTvSetLevel { .. } => "device_tv_set_level",
            ClientMsg::DeviceTvProfile { .. } => "device_tv_profile",
            _ => return Dispatched::NotHandled,
        };
        info!(?trust, verb, "device admin verb");
        let out = match msg {
            ClientMsg::DevicePairStart {
                request_id,
                name_hint,
                satellite,
                admin,
                egress,
                origin: _,
            } => {
                let (kind, hint) = match satellite {
                    Some(host) => (DeviceKind::Satellite, Some(host.clone())),
                    None => (DeviceKind::Iphone, name_hint.clone()),
                };
                // A local admin connection on the primary is a secure issuer:
                // its codes may secure a paired device.
                let started = self.pairing.lock().unwrap().start(
                    conn_key,
                    None,
                    reply.clone(),
                    hint,
                    kind,
                    admin.filter(|_| satellite.is_some()),
                    (*egress).filter(|_| satellite.is_some()),
                    true,
                    Instant::now(),
                );
                self.schedule_expiry();
                let (server_url, server_fingerprint) = self.pair_link(&started.code);
                ServerMsg::DevicePairing {
                    request_id: request_id.clone(),
                    pairing_id: started.pairing_id,
                    server_url,
                    code: started.code,
                    expires_at: started.expires_at,
                    server_fingerprint,
                }
            }
            ClientMsg::DevicePairCancel {
                request_id,
                pairing_id,
                origin: _,
            } => {
                if self
                    .pairing
                    .lock()
                    .unwrap()
                    .cancel(pairing_id, conn_key, None)
                {
                    // The outcome (`cancelled`) already went to this connection.
                    return Dispatched::Handled;
                }
                admin_error(request_id, "unknown_pairing")
            }
            ClientMsg::DeviceList { .. } => self.devices_msg(),
            ClientMsg::DeviceTvRequests { request_id } => self.tv_requests_msg(request_id),
            ClientMsg::DeviceTvApprove { request_id, code } => {
                self.tv_decide(request_id, code, true)
            }
            ClientMsg::DeviceTvDeny { request_id, code } => self.tv_decide(request_id, code, false),
            ClientMsg::DeviceTvSetLevel {
                request_id,
                device,
                host,
                tag,
                level,
            } => self.tv_set_level(request_id, device, host, tag.as_deref(), *level),
            ClientMsg::DeviceTvProfile { request_id, device } => {
                self.tv_profile_msg(request_id, device)
            }
            ClientMsg::DeviceRevoke { request_id, device } => match self.registry.resolve(device) {
                Err(e) => admin_error(request_id, revoke_reason(e)),
                Ok(target) => {
                    let was_connected = self.is_connected(&target.id);
                    let revoked = self.registry.revoke(&target.id, RevokedBy::Operator);
                    self.client_diag().forget(&target.id);
                    // In effect even when `NotSaved`: Act goes with the record.
                    self.act_changed(&target.id, None);
                    self.end_looks(&target.id);
                    match revoked {
                        Ok(_) => {
                            self.broadcast_devices();
                            ServerMsg::DeviceRevoked {
                                request_id: request_id.clone(),
                                device_id: target.id,
                                was_connected,
                            }
                        }
                        Err(e) => admin_error(request_id, revoke_reason(e)),
                    }
                }
            },
            ClientMsg::DeviceRename {
                request_id,
                device,
                name,
            } => {
                match self.registry.rename(device, name) {
                    Ok(done) => {
                        self.send_rosters();
                        // The asker's answer goes first, then the new list.
                        let _ = reply.send(ServerMsg::DeviceRenamed {
                            request_id: request_id.clone(),
                            device_id: done.id,
                            old_name: done.old_name,
                            name: done.name,
                        });
                        self.broadcast_devices();
                        return Dispatched::Handled;
                    }
                    Err(e) => {
                        // In effect even when `NotSaved`: everyone is told.
                        if e == RenameError::NotSaved {
                            self.send_rosters();
                            self.broadcast_devices();
                        }
                        admin_error(request_id, rename_reason(e))
                    }
                }
            }
            ClientMsg::DeviceSetAdmin {
                request_id,
                host,
                admin,
            } => match self.registry.set_admin(host, *admin) {
                Ok(_) => {
                    self.broadcast_devices();
                    self.devices_msg()
                }
                Err(e) => admin_error(request_id, revoke_reason(e)),
            },
            ClientMsg::DeviceSetTier {
                request_id,
                device,
                tier,
            } => match self.set_tier(device, *tier) {
                Ok(()) => self.devices_msg(),
                Err(reason) => admin_error(request_id, reason),
            },
            _ => return Dispatched::NotHandled,
        };
        let _ = reply.send(out);
        Dispatched::Handled
    }

    /// A device-admin verb from a satellite's uplink, judged per level (see
    /// the table in the W10 plan). The level used is the lower of the
    /// connection's snapshot and the record's level now, so a verb already
    /// buffered when a level was lowered is judged at the lower one; a record
    /// that is no longer an active satellite gets nothing.
    ///
    /// Satellite records are changed only from the primary's own CLI:
    /// `DeviceSetAdmin`, an enrolment code, and the revoke of any satellite
    /// record are refused at every level.
    fn dispatch_satellite(
        self: &Arc<Self>,
        msg: &ClientMsg,
        snapshot: SatelliteAdmin,
        ws_device: Option<&str>,
        secure: bool,
        conn_key: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) -> Dispatched {
        if let ClientMsg::DeviceAcceptancesReport { accepted } = msg {
            self.accept_report(ws_device, accepted);
            return Dispatched::Handled;
        }
        let Some(request_id) = satellite_verb_request_id(msg) else {
            return Dispatched::NotHandled;
        };
        let level = ws_device
            .and_then(|id| self.registry.satellite_info(id))
            .map(|rec| snapshot.min_with(rec.admin))
            .unwrap_or(SatelliteAdmin::Off);
        info!(level = level.as_str(), "satellite device admin verb");
        let refuse = || admin_error(request_id, NOT_PERMITTED);
        let can_revoke = level.rank() >= SatelliteAdmin::RevokeOnly.rank();
        let out = match msg {
            ClientMsg::DeviceList { .. } if level != SatelliteAdmin::Off => self.devices_msg(),
            ClientMsg::DeviceRevoke { device, .. } if can_revoke => {
                match self.registry.resolve(device) {
                    Err(e) => admin_error(request_id, revoke_reason(e)),
                    // A satellite record is never revoked from an uplink, itself
                    // included. Answered exactly like a name that does not exist,
                    // so the refusal does not say which host names are enrolled.
                    Ok(target)
                        if self
                            .registry
                            .kind_of(&target.id)
                            .is_none_or(|k| !k.is_device()) =>
                    {
                        admin_error(request_id, revoke_reason(RevokeError::Unknown))
                    }
                    Ok(target) => {
                        let was_connected = self.is_connected(&target.id);
                        let revoked = self.registry.revoke(&target.id, RevokedBy::Operator);
                        self.client_diag().forget(&target.id);
                        self.act_changed(&target.id, None);
                        self.end_looks(&target.id);
                        match revoked {
                            Ok(_) => {
                                self.broadcast_devices();
                                ServerMsg::DeviceRevoked {
                                    request_id: request_id.to_string(),
                                    device_id: target.id,
                                    was_connected,
                                }
                            }
                            Err(e) => admin_error(request_id, revoke_reason(e)),
                        }
                    }
                }
            }
            ClientMsg::DevicePairStart {
                satellite: None,
                name_hint,
                origin,
                ..
            } if level == SatelliteAdmin::Full => {
                // A code a satellite relays may secure a paired device only
                // when the uplink is TLS and the satellite's own token is
                // secured now: else the code may have crossed the network in
                // the clear on its way to the Mac that shows it.
                let issuer_secure = secure
                    && ws_device
                        .and_then(|id| self.registry.rotation_subject(id))
                        .is_some_and(|s| s.token_secured);
                let started = self.pairing.lock().unwrap().start_capped(
                    conn_key,
                    origin.clone(),
                    reply.clone(),
                    name_hint.clone(),
                    DeviceKind::Iphone,
                    None,
                    None,
                    issuer_secure,
                    Instant::now(),
                );
                let Some(started) = started else {
                    let _ = reply.send(admin_error(request_id, "too_many_pairings"));
                    return Dispatched::Handled;
                };
                self.schedule_expiry();
                let (server_url, server_fingerprint) = self.pair_link(&started.code);
                ServerMsg::DevicePairing {
                    request_id: request_id.to_string(),
                    pairing_id: started.pairing_id,
                    server_url,
                    code: started.code,
                    expires_at: started.expires_at,
                    server_fingerprint,
                }
            }
            // Raising Act on a device is the widest thing an uplink can ask for:
            // `full` only. Withdrawing narrows, so `revoke_only` may.
            ClientMsg::DeviceSetTier {
                device,
                tier: ActTierChange::Act,
                ..
            } if level == SatelliteAdmin::Full => match self.set_tier(device, ActTierChange::Act) {
                Ok(()) => self.devices_msg(),
                Err(reason) => admin_error(request_id, reason),
            },
            ClientMsg::DeviceSetTier {
                device,
                tier: ActTierChange::Watch,
                ..
            } if can_revoke => match self.set_tier(device, ActTierChange::Watch) {
                Ok(()) => self.devices_msg(),
                Err(reason) => admin_error(request_id, reason),
            },
            ClientMsg::DevicePairCancel {
                pairing_id, origin, ..
            } if can_revoke => {
                if self
                    .pairing
                    .lock()
                    .unwrap()
                    .cancel(pairing_id, conn_key, origin.as_deref())
                {
                    // The outcome (`cancelled`) already went to this connection.
                    return Dispatched::Handled;
                }
                admin_error(request_id, "unknown_pairing")
            }
            _ => refuse(),
        };
        let _ = reply.send(out);
        Dispatched::Handled
    }

    // ── Act tier ──────────────────────────────────────────────────────────────

    /// Keep a device connection's sender so Act state can reach it, and tell
    /// it where its grant stands (right after `Welcome`).
    pub fn attach_sender(
        self: &Arc<Self>,
        device_id: &str,
        tx: mpsc::UnboundedSender<ServerMsg>,
    ) -> SenderGuard {
        let guard = self.attach_quiet_sender(device_id, tx.clone());
        let _ = tx.send(self.act_state_for(device_id));
        // A raise that is still open and unconfirmed is offered again: the
        // operator often raises first and unlocks the phone afterwards.
        if let Some(offer) = self.act_offer_for(device_id) {
            let _ = tx.send(offer);
        }
        // The cards of the work hosts that accept this device, on the new
        // connection alone.
        self.deliver_work_cards(None, Some((device_id, &tx)));
        guard
    }

    /// Keep a sender so what is sent to `device_id` reaches it, without telling
    /// it anything now: a watch's one HTTP action listens for its own results
    /// for as long as the guard lives.
    pub fn attach_quiet_sender(
        self: &Arc<Self>,
        device_id: &str,
        tx: mpsc::UnboundedSender<ServerMsg>,
    ) -> SenderGuard {
        let id = self.sender_ids.fetch_add(1, Ordering::Relaxed);
        self.senders
            .lock()
            .unwrap()
            .entry(device_id.to_string())
            .or_default()
            .push((id, tx));
        SenderGuard {
            hub: Arc::clone(self),
            device_id: device_id.to_string(),
            id,
        }
    }

    /// The offer of a raise still open for `device_id` (the same grant id and
    /// challenge a connect is given), if any.
    pub fn act_offer_for(&self, device_id: &str) -> Option<ServerMsg> {
        self.registry
            .open_offer(device_id, Instant::now())
            .map(offer_msg)
    }

    /// Send `msg` to every live connection of `device_id`.
    pub fn send_to_device(&self, device_id: &str, msg: ServerMsg) {
        if let Some(list) = self.senders.lock().unwrap().get(device_id) {
            for (_, tx) in list {
                let _ = tx.send(msg.clone());
            }
        }
    }

    /// Where a device's Act grant stands: its tier (`pending` while a raise is
    /// open), its key id, and the connected personal satellites whose last
    /// report accepts the device's **current** key.
    pub fn act_state_for(&self, device_id: &str) -> ServerMsg {
        self.act_state_with(device_id, None)
    }

    fn act_state_with(&self, device_id: &str, alert: Option<ActAlert>) -> ServerMsg {
        let now = Utc::now();
        let (tier, key_id) = self.registry.act_tier(device_id, Instant::now());
        let mut hosts_accepted: Vec<String> = Vec::new();
        if let Some(key_id) = &key_id {
            let reports = self.accepted_by_host.lock().unwrap();
            hosts_accepted = self
                .router
                .personal_hosts()
                .into_iter()
                .filter(|host| {
                    reports
                        .get(host)
                        .is_some_and(|r| r.contains(&(device_id.to_string(), key_id.clone())))
                })
                .collect();
        }
        ServerMsg::DeviceActState {
            tier,
            key_id,
            hosts_accepted,
            server_time_ms: now.timestamp_millis().max(0) as u64,
            alert,
        }
    }

    fn push_act_state(&self, device_id: &str, alert: Option<ActAlert>) {
        self.send_to_device(device_id, self.act_state_with(device_id, alert));
    }

    /// The devices holding Act and their keys, under this run's own boot id.
    /// A satellite is sent its own (`send_roster_to`), whose boot is its
    /// connection's; both share one rising sequence.
    pub fn roster_msg(&self) -> ServerMsg {
        self.roster_with_boot(self.roster_boot.clone())
    }

    /// Send `host` its roster, under a boot id fresh for its current uplink
    /// connection (this run's id and the connection's), so a satellite starts
    /// each session afresh: a forged huge sequence wedges one session at most.
    /// The boot is read from the connection the frame is sent down, under one
    /// lock, so a roster can never reach a newer connection under an older
    /// connection's boot. Lock order: the router's host table, then the sequence.
    fn send_roster_to(&self, host: &str) {
        self.router.send_server_to_host_with(host, |conn| {
            self.roster_with_boot(format!("{}.{conn}", self.roster_boot))
        });
    }

    fn roster_with_boot(&self, boot: String) -> ServerMsg {
        let mut seq = self.roster_seq.lock().unwrap();
        *seq += 1;
        ServerMsg::DeviceActRoster {
            boot,
            seq: *seq,
            devices: self.registry.act_roster(),
        }
    }

    /// Send every connected satellite its roster (a work one too: it takes a
    /// device's decision answer, and only that).
    fn send_rosters(&self) {
        for host in self.router.connected_hosts() {
            self.send_roster_to(&host);
        }
    }

    /// A satellite just connected: tell it the roster, and forget any report
    /// and any decision card left by an earlier connection of the same host.
    pub fn host_connected(&self, host: &str) {
        self.accepted_by_host.lock().unwrap().remove(host);
        self.work_cards.lock().unwrap().forget_host(host);
        self.send_roster_to(host);
    }

    /// A satellite's uplink ended: what it accepted counts for nothing now,
    /// and no decision card of it is held.
    pub fn host_disconnected(&self, host: &str) {
        self.work_cards.lock().unwrap().forget_host(host);
        let had = self.accepted_by_host.lock().unwrap().remove(host).is_some();
        if had {
            self.push_act_state_to_all();
        }
    }

    fn push_act_state_to_all(&self) {
        let ids: Vec<String> = self.senders.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.push_act_state(&id, None);
        }
    }

    /// Act changed for `device_id` (withdraw, revoke, unpair, contest): the
    /// personal satellites get the new roster at once and the device its state.
    fn act_changed(&self, device_id: &str, alert: Option<ActAlert>) {
        self.send_rosters();
        self.push_act_state(device_id, alert);
    }

    /// Raise or withdraw Act on the device `selector` names (the CLI, a
    /// full-admin Mac app, or an agent session: a raise alone changes nothing).
    fn set_tier(self: &Arc<Self>, selector: &str, tier: ActTierChange) -> Result<(), &'static str> {
        match tier {
            ActTierChange::Act => {
                let (device_id, raise) = self
                    .registry
                    .raise_act(selector, Instant::now())
                    .map_err(|e| e.reason())?;
                info!(device = %device_id, "Act raised");
                self.send_to_device(&device_id, offer_msg(raise));
                self.push_act_state(&device_id, None);
                self.schedule_raise_sweep();
            }
            ActTierChange::Watch => {
                let device_id = self.registry.resolve(selector).map_err(revoke_reason)?.id;
                let withdrawn = self.registry.withdraw_act(&device_id);
                // A withdraw is in effect in memory even when it could not be
                // saved: satellites and the device hear it either way.
                info!(device = %device_id, "Act withdrawn");
                self.act_changed(&device_id, None);
                self.broadcast_devices();
                withdrawn.map_err(|e| e.reason())?;
                return Ok(());
            }
        }
        self.broadcast_devices();
        Ok(())
    }

    /// Lapse an unconfirmed raise when its time is up, and tell the device.
    fn schedule_raise_sweep(self: &Arc<Self>) {
        let hub = Arc::clone(self);
        let ttl = self.registry.act_raise_ttl();
        tokio::spawn(async move {
            tokio::time::sleep(ttl + Duration::from_millis(5)).await;
            let lapsed = hub.registry.sweep_raises(Instant::now());
            for id in &lapsed {
                hub.push_act_state(id, Some(ActAlert::Lapsed));
            }
            if !lapsed.is_empty() {
                hub.broadcast_devices();
            }
        });
    }

    /// May `device_id` be shown a picture right now: an active record that is
    /// an iPhone or an iPad (agent visuals).
    pub fn may_be_shown_pictures(&self, device_id: &str) -> bool {
        matches!(
            self.registry.standing(device_id),
            Some(super::devices::DeviceStanding::Active)
        ) && self
            .registry
            .kind_of(device_id)
            .is_some_and(super::act::images::kind_may_send_pictures)
    }

    /// The primary's router of device actions.
    pub fn act_router(&self) -> &super::act::primary::ActRouter {
        &self.act
    }

    /// Did the **personal** satellite `host`'s last report accept `device_id`
    /// under its current key? (Approvals, cards and sends: never a work host.)
    pub fn host_accepts(&self, host: &str, device_id: &str) -> bool {
        self.host_accepts_among(host, device_id, &self.router.personal_hosts())
    }

    /// A work satellite's decision card, from its `act_reply` frame: checked,
    /// held in memory and written to the Act devices that host accepts. `false`
    /// (counted, never described) for a record that is not a work host, a card
    /// naming another host, a tag or request id out of shape, content that
    /// stays on the Mac, or an ended deadline. The card is never logged.
    pub(super) fn accept_decision_card(
        &self,
        record: &super::router::SatelliteRecord,
        msg: ServerMsg,
    ) -> bool {
        use super::act::decide::{stays_on_host, MAX_CHOICE_ID_BYTES};
        let now = Utc::now();
        let ServerMsg::DeviceDecisionCard {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            host,
            deadline,
            stays_on_host: stay,
            ..
        } = &msg
        else {
            return false;
        };
        let ok = record.egress == Egress::Work
            && host.as_deref() == Some(record.name.as_str())
            && super::uplink_redact::is_focus_tag(tag)
            && super::uplink_redact::tag_ok_request_id(request_id)
            && stay.is_none()
            && stays_on_host(prompt, detail.as_deref(), choices).is_none()
            && !choices.is_empty()
            && choices.iter().all(|c| {
                !c.id.is_empty()
                    && c.id.len() <= MAX_CHOICE_ID_BYTES
                    && !c.id.chars().any(char::is_control)
            })
            && deadline.is_none_or(|d| d > now);
        if !ok {
            self.card_drops.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let (rid, deadline) = (request_id.clone(), *deadline);
        self.work_cards
            .lock()
            .unwrap()
            .put(&record.name, &rid, msg, deadline, now);
        self.deliver_work_cards(Some(&record.name), None);
        true
    }

    /// May a decision card of work host `host` be written to `device_id`?
    /// The device holds Act now, is an iPhone or iPad, and the host's last
    /// report accepts it.
    fn card_eligible(&self, host: &str, device_id: &str) -> bool {
        self.registry.act_key(device_id).is_some()
            && self.host_accepts_decisions(host, device_id)
            && self.registry.kind_of(device_id).is_some_and(|k| {
                let r = k.rules();
                r.transport == KindTransport::WebSocket && r.may_receive_approval_cards
            })
    }

    /// Write the cards held (`host`'s alone when given) to the Act devices they
    /// may go to, and only to those: with `to`, to that device's new connection
    /// (a reconnect) whether or not it was sent before; without, to every live
    /// connection of each eligible device not yet written the card. Never the
    /// broadcast channel.
    pub(super) fn deliver_work_cards(
        &self,
        host: Option<&str>,
        to: Option<(&str, &mpsc::UnboundedSender<ServerMsg>)>,
    ) {
        let now = Utc::now();
        let live = self.work_cards.lock().unwrap().live(host, now);
        if live.is_empty() {
            return;
        }
        let devices: Vec<String> = match to {
            Some((device, _)) => vec![device.to_string()],
            None => self.senders.lock().unwrap().keys().cloned().collect(),
        };
        for (h, rid, card) in live {
            // A session the host stopped listing (it turned sensitive, or its
            // repository protected) is no one's card.
            if !self.work_card_listed(&h, &card) {
                continue;
            }
            for device in &devices {
                if !self.card_eligible(&h, device) {
                    continue;
                }
                // Claimed under the cards' lock: a card forgotten since the
                // snapshot is not written, and a device is written it once.
                let claimed =
                    self.work_cards
                        .lock()
                        .unwrap()
                        .claim(&h, &rid, device, to.is_some(), now);
                if !claimed {
                    continue;
                }
                match to {
                    Some((_, tx)) => {
                        let _ = tx.send(card.clone());
                    }
                    None => self.send_to_device(device, card.clone()),
                }
            }
        }
    }

    /// Does `host`'s published registry still list the card's tag?
    fn work_card_listed(&self, host: &str, card: &ServerMsg) -> bool {
        matches!(card, ServerMsg::DeviceDecisionCard { tag, .. } if self.router.lists(host, tag))
    }

    /// `host` published its registry (or a focus list): a card whose session it
    /// no longer lists is dropped, and the ones it lists go to the devices
    /// that may have them.
    pub(super) fn registry_published(&self, host: &str, msg: &ServerMsg) {
        if !matches!(
            msg,
            ServerMsg::FocusRegistryUpdated { .. }
                | ServerMsg::FocusListResp { .. }
                | ServerMsg::FocusCreated { .. }
        ) {
            return;
        }
        if !matches!(msg, ServerMsg::FocusCreated { .. }) {
            self.work_cards
                .lock()
                .unwrap()
                .retain_tags(host, |tag| self.router.lists(host, tag));
        }
        self.deliver_work_cards(Some(host), None);
    }

    /// Was `host`'s card for `request_id` written to `device_id`, and is it
    /// still held and its session still listed? (What the shell's
    /// `you_may_answer` is judged by.)
    pub fn work_card_delivered(&self, host: &str, request_id: &str, device_id: &str) -> bool {
        let listed = {
            let live = self.work_cards.lock().unwrap().live(Some(host), Utc::now());
            live.iter()
                .find(|(_, rid, _)| rid == request_id)
                .is_some_and(|(_, _, card)| self.work_card_listed(host, card))
        };
        listed
            && self
                .work_cards
                .lock()
                .unwrap()
                .delivered(host, request_id, device_id, Utc::now())
    }

    /// The decision resolved on `host`: its card is dropped.
    pub(super) fn forget_work_card(&self, host: &str, request_id: &str) {
        self.work_cards.lock().unwrap().forget(host, request_id);
    }

    /// How many work decision cards are held. The only thing a diagnostic says
    /// of them.
    pub fn work_cards_held(&self) -> usize {
        let mut cards = self.work_cards.lock().unwrap();
        cards.prune(Utc::now());
        cards.len()
    }

    /// Cards from a satellite that were not held.
    pub fn card_drops(&self) -> u64 {
        self.card_drops.load(Ordering::Relaxed)
    }

    /// [`Self::host_accepts`] for any connected satellite, work included: the
    /// one verb a work host takes is a decision's answer.
    pub fn host_accepts_decisions(&self, host: &str, device_id: &str) -> bool {
        self.host_accepts_among(host, device_id, &self.router.connected_hosts())
    }

    fn host_accepts_among(&self, host: &str, device_id: &str, connected: &[String]) -> bool {
        let Some(key) = self.registry.act_key(device_id) else {
            return false;
        };
        let key_id = super::act::proof::key_id(&key);
        connected.iter().any(|h| h == host)
            && self
                .accepted_by_host
                .lock()
                .unwrap()
                .get(host)
                .is_some_and(|r| r.contains(&(device_id.to_string(), key_id)))
    }

    /// A paired device's read of one Perri decision's review text on a personal
    /// satellite: the device holds Act now (an iPhone or iPad), the host is
    /// connected and personal and its last report accepts the device, the
    /// decision id is in shape, and the status-read rate holds; then routed,
    /// and the one answer re-checked when it comes back. A refusal is a typed
    /// `perri_review_text` (or `host_unavailable`) to this connection only.
    fn perri_review_read(
        &self,
        device_id: &str,
        conn_key: &str,
        host: &str,
        decision_id: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) {
        use super::act::primary::ActHub;
        use super::protocol::HostUnavailableReason;
        use crate::data::perri_decisions::device::ReviewWithheld;
        use crate::ipc::router::perri_review_withheld as withheld;
        let now = Instant::now();
        let refuse = |why| {
            let _ = reply.send(withheld(host, decision_id, why));
        };
        let phone = ActHub::device_kind(self, device_id)
            .is_some_and(|k| !k.rules().wrist_limits && !k.rules().read_only);
        if ActHub::act_key(self, device_id).is_none() || !phone {
            return refuse(ReviewWithheld::NotAccepted);
        }
        let router = self.router();
        let unavailable = match router.host_egress(host) {
            None => Some(HostUnavailableReason::NotConnected),
            Some(Egress::Work) => Some(HostUnavailableReason::EgressMetadata),
            Some(Egress::Personal) => None,
        };
        if let Some(reason) = unavailable {
            let _ = reply.send(ServerMsg::HostUnavailable {
                host: host.chars().filter(|c| !c.is_control()).take(128).collect(),
                reason,
            });
            return;
        }
        if !ActHub::host_accepts(self, host, device_id) {
            return refuse(ReviewWithheld::NotAccepted);
        }
        if !crate::data::perri_decisions::valid_id(decision_id) {
            return refuse(ReviewWithheld::NotOpen);
        }
        if !router.take_perri_read(device_id, now) {
            let _ = reply.send(ServerMsg::HostUnavailable {
                host: host.to_string(),
                reason: HostUnavailableReason::Busy,
            });
            return;
        }
        let ask = crate::ipc::router::PerriReadAsk {
            host,
            decision_id,
            device_id,
            conn_key,
        };
        if let Err(reason) = router.route_perri_review_read(&ask, reply, now) {
            let _ = reply.send(ServerMsg::HostUnavailable {
                host: host.to_string(),
                reason,
            });
        }
    }

    /// A paired device's read of what a new session on a personal satellite
    /// can be started with: an iPhone or iPad holding Act now, the host
    /// connected and personal and its last report accepting the device, and
    /// the status-read rate; then routed, and the one answer re-checked when it
    /// comes back. A refusal goes to this connection only.
    fn new_session_options(
        &self,
        device_id: &str,
        conn_key: &str,
        host: &str,
        request_id: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) {
        use super::act::primary::ActHub;
        use super::protocol::{HostUnavailableReason, NewSessionGate};
        use crate::ipc::router::{closed_options, OptionsAsk};
        let now = Instant::now();
        // A host name and a request id are echoed: both bounded.
        let bounded = |s: &str| {
            s.chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect::<String>()
        };
        let (host_echo, request_id) = (bounded(host), bounded(request_id));
        let refuse = || {
            let closed = closed_options(&host_echo, &request_id, NewSessionGate::NotAccepted);
            let _ = reply.send(closed);
        };
        let unavailable = |reason| {
            let _ = reply.send(ServerMsg::HostUnavailable {
                host: host_echo.clone(),
                reason,
            });
        };
        let may =
            ActHub::device_kind(self, device_id).is_some_and(|k| k.rules().may_start_sessions);
        if ActHub::act_key(self, device_id).is_none() || !may {
            return refuse();
        }
        let router = self.router();
        match router.host_egress(host) {
            None => return unavailable(HostUnavailableReason::NotConnected),
            Some(Egress::Work) => return unavailable(HostUnavailableReason::EgressMetadata),
            Some(Egress::Personal) => {}
        }
        if !ActHub::host_accepts(self, host, device_id) {
            return refuse();
        }
        if !router.take_perri_read(device_id, now) {
            return unavailable(HostUnavailableReason::Busy);
        }
        let ask = OptionsAsk {
            host,
            request_id: &request_id,
            device_id,
            conn_key,
        };
        if let Err(reason) = router.route_new_session_options(&ask, reply, now) {
            unavailable(reason);
        }
    }

    /// The pre-dispatch hook for the paired device's Act verbs: the confirm,
    /// and (slice 2) send, stop and status. The device acts only as its own
    /// record: the id comes from the connection, never from the frame. Every
    /// other peer is left for the normal refusal path.
    pub fn act_dispatch(
        self: &Arc<Self>,
        msg: &ClientMsg,
        trust: PeerTrust,
        ws_device: Option<&str>,
        conn_key: &str,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) -> Dispatched {
        let (PeerTrust::Paired, Some(device_id)) = (trust, ws_device) else {
            return Dispatched::NotHandled;
        };
        if let ClientMsg::DeviceActPairWatch { nonce, proof } = msg {
            self.pair_watch_request(device_id, conn_key, nonce, proof, reply);
            return Dispatched::Handled;
        }
        if matches!(
            msg,
            ClientMsg::DeviceActSend { .. }
                | ClientMsg::DeviceActStop { .. }
                | ClientMsg::DeviceActAnswer { .. }
                | ClientMsg::DeviceActApprove { .. }
                | ClientMsg::DeviceActDecide { .. }
                | ClientMsg::DeviceActPerriQueue { .. }
                | ClientMsg::DeviceActPerriStart { .. }
                | ClientMsg::DeviceActPerriDecide { .. }
                | ClientMsg::DeviceActPerriAuto { .. }
                | ClientMsg::DevicePerriAutoOff { .. }
                | ClientMsg::DeviceActSessionCreate { .. }
                | ClientMsg::DeviceActStatus { .. }
        ) {
            self.act.handle(&**self, device_id, msg);
            return Dispatched::Handled;
        }
        if let ClientMsg::NewSessionOptionsGet { host, request_id } = msg {
            self.new_session_options(device_id, conn_key, host, request_id, reply);
            return Dispatched::Handled;
        }
        if let ClientMsg::PerriReviewRead { host, decision_id } = msg {
            self.perri_review_read(device_id, conn_key, host, decision_id, reply);
            return Dispatched::Handled;
        }
        let ClientMsg::DeviceActConfirm {
            grant_id,
            public_key,
            signature,
        } = msg
        else {
            return Dispatched::NotHandled;
        };
        match self
            .registry
            .confirm_act(device_id, grant_id, public_key, signature, Instant::now())
        {
            Ok(ConfirmOutcome::Confirmed { .. }) => {
                info!(device = %device_id, "Act confirmed on the device");
                self.act_changed(device_id, None);
                self.broadcast_devices();
            }
            Ok(ConfirmOutcome::AlreadyConfirmed) => {
                let _ = reply.send(self.act_state_for(device_id));
            }
            Err(ActGrantError::Contested) => {
                warn!(device = %device_id, "two devices answered one Act raise: voided");
                self.act_changed(device_id, Some(ActAlert::Contested));
                // Every admin client hears why before it sees the new `Devices`
                // (`DeviceAdminError` under no request).
                self.broadcast_admin_error(ACT_CONTESTED_REASON);
                self.broadcast_devices();
            }
            Err(ActGrantError::BadProofsVoided) => {
                warn!(device = %device_id, "three bad Act proofs: the raise is void");
                let _ = reply.send(ServerMsg::Error {
                    message: format!("act_{}", ActGrantError::BadProof.reason()),
                });
                self.push_act_state(device_id, None);
                self.broadcast_admin_error(ACT_BAD_PROOFS_REASON);
                self.broadcast_devices();
            }
            Err(ActGrantError::Lapsed) => {
                let _ = reply.send(self.act_state_with(device_id, Some(ActAlert::Lapsed)));
            }
            Err(e) => {
                let _ = reply.send(ServerMsg::Error {
                    message: format!("act_{}", e.reason()),
                });
                let _ = reply.send(self.act_state_for(device_id));
                self.broadcast_devices();
            }
        }
        Dispatched::Handled
    }

    /// An Act phone's signed request for a watch pairing code. Only a phone or
    /// iPad that holds Act may mint a second, durable device (a stolen phone
    /// token alone must not), so: standing, Act, shape, signature, freshness
    /// (60 s), replay, rate; each refusal is a `DeviceActResult` to this
    /// connection. The code is never logged.
    fn pair_watch_request(
        self: &Arc<Self>,
        device_id: &str,
        conn_key: &str,
        nonce: &str,
        proof: &super::act::ActProof,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) {
        use super::act::{proof as act_proof, rules, ActRefusal, ActState};
        let clock = self.act.clock();
        let now_ms = clock.wall_ms();
        let refuse = |reason: ActRefusal| {
            warn!(device = %device_id, reason = reason.as_str(), "a watch pairing request was refused");
            self.log_refused_watch_request(device_id, &proof.action_id, reason);
            let _ = reply.send(ServerMsg::DeviceActResult {
                action_id: super::act::loggable(&proof.action_id, super::act::LOG_ACTION_ID_MAX),
                host: String::new(),
                state: ActState::Refused,
                reason: Some(reason),
                at_ms: now_ms,
                server_time_ms: now_ms,
                by: None,
                choice: None,
                revision: None,
                run_id: None,
                tag: None,
            });
        };
        if !matches!(
            self.registry.standing(device_id),
            Some(super::devices::DeviceStanding::Active)
        ) {
            return refuse(ActRefusal::Revoked);
        }
        // A watch may hold Act, but only a phone or iPad mints a watch.
        let holds_act = self
            .registry
            .kind_of(device_id)
            .is_some_and(|k| k.rules().may_mint_watch_pairing);
        let Some(key) = self.registry.act_key(device_id).filter(|_| holds_act) else {
            return refuse(ActRefusal::NotAct);
        };
        let nonce_ok = URL_SAFE_NO_PAD
            .decode(nonce)
            .is_ok_and(|b| (16..=64).contains(&b.len()));
        if !act_proof::is_action_id(&proof.action_id) || !nonce_ok {
            return refuse(ActRefusal::Malformed);
        }
        let verified = act_proof::action_bytes(
            super::act::PAIR_WATCH_WORD,
            device_id,
            "",
            "",
            &proof.action_id,
            proof.created_at_ms,
            &rules::body_sha256(nonce.as_bytes()),
        )
        .is_ok_and(|msg| act_proof::verify(&key, &msg, &proof.sig));
        if !verified {
            return refuse(ActRefusal::BadProof);
        }
        if let Err(reason) = rules::check_fresh_pair_watch(proof.created_at_ms, now_ms) {
            return refuse(reason);
        }
        let refused = {
            let now = clock.mono();
            let mut st = self.pair_watch.lock().unwrap();
            st.seen
                .retain(|_, at| now.duration_since(*at) < PAIR_WATCH_SEEN_TTL);
            let key = (device_id.to_string(), proof.action_id.clone());
            // Spent from here on, whatever the rate check says: a request
            // refused for rate stays refused and cannot be replayed later.
            if st.seen.insert(key, now).is_some() {
                Some(ActRefusal::Malformed)
            } else {
                let hits = st.hits.entry(device_id.to_string()).or_default();
                while hits
                    .front()
                    .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
                {
                    hits.pop_front();
                }
                if hits.len() >= PAIR_WATCH_PER_MINUTE {
                    Some(ActRefusal::RateLimited)
                } else {
                    hits.push_back(now);
                    None
                }
            }
        };
        // Refused outside the lock: refusing writes to the log, which takes it.
        if let Some(reason) = refused {
            return refuse(reason);
        }
        let started = self.pairing.lock().unwrap().start_watch(
            conn_key,
            device_id,
            reply.clone(),
            Instant::now(),
        );
        self.schedule_expiry();
        info!(device = %device_id, "a watch pairing code was issued");
        let _ = reply.send(ServerMsg::DeviceWatchPairing {
            request_id: proof.action_id.clone(),
            code: started.code,
            expires_at_ms: started.expires_at.timestamp_millis().max(0) as u64,
            addresses: self.watch_addresses(),
            port: self.ws_port,
            pin: self.tls_pin(),
        });
    }

    /// One Device activity line about a phone adding a watch: which phone, what
    /// (closed words) and when. This primary's log is where it goes: Device
    /// activity is per Mac, and the primary is the Mac that mints the device.
    fn log_watch_activity(
        &self,
        phone: &str,
        action_id: &str,
        kind: super::act::ActivityKind,
        reason: Option<super::act::ActRefusal>,
    ) {
        use super::act::{ActState, ActivityEntry};
        self.act.log().append(&ActivityEntry {
            ts: self.act.clock().now_utc(),
            device_id: super::act::loggable(phone, super::act::LOG_DEVICE_ID_MAX),
            device_name: self.registry.name_of(phone).unwrap_or_default(),
            host: String::new(),
            tag: String::new(),
            focus_label: None,
            kind,
            action_id: super::act::loggable(action_id, super::act::LOG_ACTION_ID_MAX),
            result: reason.map(|_| ActState::Refused),
            reason,
            suppressed: 0,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: None,
        });
    }

    /// A refused watch-pairing request, at most [`PAIR_WATCH_PER_MINUTE`] lines
    /// a minute per phone.
    fn log_refused_watch_request(
        &self,
        phone: &str,
        action_id: &str,
        reason: super::act::ActRefusal,
    ) {
        let now = self.act.clock().mono();
        let allowed = {
            let mut st = self.pair_watch.lock().unwrap();
            let q = st.logged_refusals.entry(phone.to_string()).or_default();
            while q
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
            {
                q.pop_front();
            }
            let allowed = q.len() < PAIR_WATCH_PER_MINUTE;
            if allowed {
                q.push_back(now);
            }
            allowed
        };
        if allowed {
            self.log_watch_activity(
                phone,
                action_id,
                super::act::ActivityKind::RefusedAction,
                Some(reason),
            );
        }
    }

    /// Tell every admin client something under no request id.
    fn broadcast_admin_error(&self, reason: &str) {
        if let Some(tx) = self.broadcast.get() {
            let _ = tx.send(admin_error("", reason));
        }
    }

    /// A satellite's report of the devices it accepted (personal or work: a
    /// work satellite's is what lets a device answer its decisions); it
    /// replaces that host's earlier report.
    fn accept_report(&self, ws_device: Option<&str>, accepted: &[super::act::AcceptedDevice]) {
        let Some(info) = ws_device.and_then(|id| self.registry.satellite_info(id)) else {
            return;
        };
        self.apply_report(&info.name, info.egress, accepted);
    }

    /// Apply a satellite's acceptance report as it arrives on its uplink, in
    /// the order of that uplink's frames (see `UplinkSession::read`): a card
    /// sent after the report is judged against it, never against the report
    /// before. The satellite is the connection's own record.
    pub(super) fn apply_uplink_report(
        &self,
        satellite: &super::router::SatelliteRecord,
        accepted: &[super::act::AcceptedDevice],
    ) {
        self.apply_report(&satellite.name, satellite.egress, accepted);
    }

    fn apply_report(&self, name: &str, _egress: Egress, accepted: &[super::act::AcceptedDevice]) {
        // Bounded: a satellite cannot make the table grow without end.
        let set: HashSet<(String, String)> = accepted
            .iter()
            .take(256)
            .map(|a| (a.device_id.clone(), a.key_id.clone()))
            .collect();
        {
            let mut reports = self.accepted_by_host.lock().unwrap();
            if reports.get(name) == Some(&set) {
                return;
            }
            reports.insert(name.to_string(), set);
        }
        self.push_act_state_to_all();
        // With nobody accepted on a work host its cards go to no one: they are
        // dropped (the host sends them again once a device is accepted).
        if accepted.is_empty() {
            self.work_cards.lock().unwrap().forget_host(name);
        }
        // A device newly accepted by a work host is given the cards it holds.
        self.deliver_work_cards(Some(name), None);
    }

    /// Acceptance reports dropped from `work` satellites (never content).
    pub fn report_drops(&self) -> u64 {
        self.report_drops.load(Ordering::Relaxed)
    }

    /// Sweep the table when the newest pairing is due, so an expiry reaches its
    /// issuer on time rather than on the next attempt.
    fn schedule_expiry(self: &Arc<Self>) {
        let hub = Arc::clone(self);
        let ttl = self.pairing.lock().unwrap().ttl();
        tokio::spawn(async move {
            tokio::time::sleep(ttl + Duration::from_millis(5)).await;
            hub.pairing.lock().unwrap().sweep(Instant::now());
            hub.notify_tv_requests_changed();
        });
    }

    /// Set a satellite's admin level (the CLI's `device admin`).
    pub fn set_admin(&self, host: &str, level: SatelliteAdmin) -> Result<(), RevokeError> {
        self.registry.set_admin(host, level).map(|_| ())
    }
}

/// Who the push engine may tell about a satellite session's held approvals
/// (device approvals slice 2): exactly who the router would deliver that
/// session's card to. Weak: the hub owns the engine through its cell.
pub struct HubApprovalEligibility(pub std::sync::Weak<DeviceHub>);

impl crate::push::ApprovalEligibility for HubApprovalEligibility {
    fn may_answer(&self, host: &str, device_id: &str) -> bool {
        use super::act::primary::ActHub;
        self.0.upgrade().is_some_and(|hub| {
            ActHub::act_key(&*hub, device_id).is_some() && hub.host_accepts(host, device_id)
        })
    }

    fn attached_with_cards(&self, device_id: &str, host: &str, tag: &str) -> bool {
        self.0
            .upgrade()
            .is_some_and(|hub| hub.router.attached_with_cards(device_id, host, tag))
    }

    fn session_shared(&self, host: &str, tag: &str) -> bool {
        self.0
            .upgrade()
            .is_some_and(|hub| hub.router.publishes(host, tag))
    }

    fn host_settled(&self, host: &str) -> bool {
        self.0.upgrade().is_some_and(|hub| {
            hub.router.personal_hosts().iter().any(|h| h == host)
                && hub.accepted_by_host.lock().unwrap().contains_key(host)
                && hub.router.has_published(host)
        })
    }
}

impl super::act::primary::ActHub for DeviceHub {
    fn act_key(&self, device_id: &str) -> Option<super::act::proof::PublicKey> {
        self.registry.act_key(device_id)
    }

    fn device_name(&self, device_id: &str) -> Option<String> {
        self.registry.name_of(device_id)
    }

    fn device_kind(&self, device_id: &str) -> Option<super::devices::DeviceKind> {
        self.registry.kind_of(device_id)
    }

    // For the checks a decide is held to, any connected satellite counts: the
    // egress arms of the primary's routing keep a work host to a decide.
    fn host_accepts(&self, host: &str, device_id: &str) -> bool {
        DeviceHub::host_accepts_decisions(self, host, device_id)
    }

    fn router(&self) -> &Router {
        &self.router
    }

    fn send_to_device(&self, device_id: &str, msg: ServerMsg) {
        DeviceHub::send_to_device(self, device_id, msg)
    }

    fn wrist_passed(&self, device_id: &str, host: &str, card_id: &str, card_digest: &str) -> bool {
        DeviceHub::wrist_passed(self, device_id, host, card_id, card_digest)
    }

    fn client_build(&self, device_id: &str) -> Option<super::client_build::ClientBuild> {
        self.client_build_of(device_id)
    }
}

fn revoke_reason(e: RevokeError) -> &'static str {
    match e {
        RevokeError::Unknown => "unknown_device",
        RevokeError::Ambiguous => "ambiguous_name",
        RevokeError::NotSaved => "not_saved",
    }
}

fn rename_reason(e: RenameError) -> &'static str {
    match e {
        RenameError::Unknown => "unknown_device",
        RenameError::Ambiguous => "ambiguous_name",
        RenameError::Satellite => "rename_satellite",
        RenameError::Empty => "name_empty",
        RenameError::Taken => "name_taken",
        RenameError::NotSaved => "not_saved",
    }
}

fn tv_profile_reason(e: TvProfileError) -> &'static str {
    match e {
        TvProfileError::NotFound => "not_found",
        TvProfileError::Ambiguous => "ambiguous_name",
        TvProfileError::NotATv => "not_a_tv",
        TvProfileError::NotSaved => "not_saved",
    }
}

/// A broadcast `DeviceAdminError` under no request id: two devices answered an
/// Act raise. Sent before the `Devices` frame that shows the device back on Watch.
pub const ACT_CONTESTED_REASON: &str = "act_contested";

/// A broadcast `DeviceAdminError` under no request id: three bad proofs voided
/// an Act raise. Sent before the `Devices` frame that shows it.
pub const ACT_BAD_PROOFS_REASON: &str = "act_bad_proofs";

fn offer_msg(raise: super::devices::ActRaise) -> ServerMsg {
    ServerMsg::DeviceActOffer {
        grant_id: raise.grant_id,
        challenge: raise.challenge,
        expires_at: raise.expires_at,
    }
}

/// The refusal a satellite gets for a verb its level does not allow.
const NOT_PERMITTED: &str = "not_permitted_on_this_mac";

fn satellite_verb_request_id(msg: &ClientMsg) -> Option<&str> {
    match msg {
        ClientMsg::DevicePairStart { request_id, .. }
        | ClientMsg::DevicePairCancel { request_id, .. }
        | ClientMsg::DeviceList { request_id }
        | ClientMsg::DeviceRevoke { request_id, .. }
        | ClientMsg::DeviceSetTier { request_id, .. }
        | ClientMsg::DeviceSetAdmin { request_id, .. } => Some(request_id),
        _ => None,
    }
}

fn admin_error(request_id: &str, reason: &str) -> ServerMsg {
    ServerMsg::DeviceAdminError {
        request_id: request_id.to_string(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::devices::RevokeError;

    fn hub() -> (tempfile::TempDir, Arc<DeviceHub>) {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(DeviceRegistry::load(dir.path().join("devices.json")).unwrap());
        let hub = DeviceHub::new(registry, Duration::from_secs(300), "127.0.0.1".into(), 1);
        (dir, hub)
    }

    fn roster_stamp(frame: crate::ipc::uplink_wire::UplinkFrame) -> (String, u64) {
        match frame {
            crate::ipc::uplink_wire::UplinkFrame::Server {
                msg: ServerMsg::DeviceActRoster { boot, seq, .. },
            } => (boot, seq),
            other => panic!("not a roster: {other:?}"),
        }
    }

    #[test]
    fn each_uplink_connection_gets_rosters_under_its_own_boot_and_never_another_connections() {
        let (_d, hub) = hub();
        let (old_tx, mut old_rx) = mpsc::unbounded_channel();
        hub.router().register("kobe", Egress::Personal, old_tx);
        hub.host_connected("kobe");
        hub.send_rosters();
        let first = roster_stamp(old_rx.try_recv().unwrap());
        let second = roster_stamp(old_rx.try_recv().unwrap());
        assert_eq!(first.0, second.0, "one boot per connection");
        assert!(first.1 < second.1);

        // A newer connection of the same host replaces it: whatever is sent
        // from now on carries the new connection's boot, even a roster for a
        // change that raced the reconnect (no `host_connected` yet).
        let (new_tx, mut new_rx) = mpsc::unbounded_channel();
        hub.router().register("kobe", Egress::Personal, new_tx);
        hub.send_rosters();
        hub.host_connected("kobe");
        let raced = roster_stamp(new_rx.try_recv().unwrap());
        let connected = roster_stamp(new_rx.try_recv().unwrap());
        assert_ne!(raced.0, first.0, "a new boot for the new connection");
        assert_eq!(
            raced.0, connected.0,
            "the raced roster is the new connection's"
        );
        assert!(second.1 < raced.1 && raced.1 < connected.1);
        assert!(
            old_rx.try_recv().is_err(),
            "nothing more on the old connection"
        );

        // A work host is sent one too: it takes a device's answer to a decision,
        // and a device must be accepted on it first. Under its own connection's
        // boot, in the same sequence order.
        let (work_tx, mut work_rx) = mpsc::unbounded_channel();
        hub.router().register("tokyo-work", Egress::Work, work_tx);
        hub.host_connected("tokyo-work");
        hub.send_rosters();
        let on_connect = roster_stamp(work_rx.try_recv().unwrap());
        let after = roster_stamp(work_rx.try_recv().unwrap());
        assert_eq!(on_connect.0, after.0, "one boot per connection");
        assert_ne!(on_connect.0, connected.0, "not another connection's boot");
        assert!(on_connect.1 < after.1);
        assert!(work_rx.try_recv().is_err(), "one roster per send");
    }

    // ── a work host's decision cards ─────────────────────────────────────────

    use crate::ipc::act::proof::testing::TestKey;
    use crate::ipc::act::AcceptedDevice;
    use crate::ipc::protocol::{DecisionChoice, DecisionStay};
    use crate::ipc::router::SatelliteRecord;

    const WORK: &str = "tokyo-work";
    const REQUEST: &str = "11111111-1111-4111-8111-111111111111";
    const CARD_TAG: &str = "f-0a1b2c3d";
    const PROMPT: &str = "Which database should the migration target?";

    fn work_record() -> SatelliteRecord {
        SatelliteRecord {
            name: WORK.into(),
            egress: Egress::Work,
        }
    }

    fn choice(id: &str) -> DecisionChoice {
        DecisionChoice {
            id: id.into(),
            label: format!("Label {id}"),
            detail: None,
            is_default: false,
        }
    }

    fn card_with(
        edit: impl FnOnce(&mut Vec<DecisionChoice>, &mut String, &mut Option<DateTime<Utc>>),
    ) -> ServerMsg {
        let mut choices = vec![choice("a"), choice("b")];
        let mut prompt = PROMPT.to_string();
        let mut deadline = Some(Utc::now() + chrono::Duration::seconds(300));
        edit(&mut choices, &mut prompt, &mut deadline);
        ServerMsg::DeviceDecisionCard {
            tag: CARD_TAG.into(),
            request_id: REQUEST.into(),
            prompt,
            detail: None,
            choices,
            host: Some(WORK.into()),
            deadline,
            agent_class: None,
            stays_on_host: None,
        }
    }

    fn card() -> ServerMsg {
        card_with(|_, _, _| {})
    }

    fn card_where(edit: impl FnOnce(&mut ServerMsg)) -> ServerMsg {
        let mut msg = card();
        edit(&mut msg);
        msg
    }

    /// A paired device of `kind`, raised to Act under a fresh key: its id and key id.
    fn act_device(hub: &DeviceHub, name: &str, kind: DeviceKind) -> (String, String) {
        let id = hub
            .registry()
            .redeem(name, kind, None, None)
            .unwrap()
            .device_id;
        let (_, raise) = hub.registry().raise_act(&id, Instant::now()).unwrap();
        let key = TestKey::new();
        let public = key.public();
        let key_id = super::super::act::proof::key_id(&public);
        let signed =
            super::super::act::proof::grant_bytes(&id, &raise.grant_id, &raise.challenge, &key_id)
                .unwrap();
        hub.registry()
            .confirm_act(
                &id,
                &raise.grant_id,
                &public.to_b64(),
                &key.sign(&signed),
                Instant::now(),
            )
            .unwrap();
        (id, key_id)
    }

    /// `host` reports accepting `device_id` under `key_id`.
    fn host_accepts_report(hub: &DeviceHub, host: &str, egress: Egress, who: &[(&str, &str)]) {
        let accepted: Vec<AcceptedDevice> = who
            .iter()
            .map(|(d, k)| AcceptedDevice {
                device_id: (*d).into(),
                key_id: (*k).into(),
            })
            .collect();
        hub.apply_report(host, egress, &accepted);
    }

    /// A device connection: what it is written, and the guard that keeps it.
    struct Line {
        rx: mpsc::UnboundedReceiver<ServerMsg>,
        _guard: SenderGuard,
    }

    fn connect(hub: &Arc<DeviceHub>, device_id: &str) -> Line {
        let (tx, rx) = mpsc::unbounded_channel();
        Line {
            rx,
            _guard: hub.attach_quiet_sender(device_id, tx),
        }
    }

    impl Line {
        /// The decision cards this connection was written so far.
        fn cards(&mut self) -> Vec<ServerMsg> {
            let mut out = Vec::new();
            while let Ok(m) = self.rx.try_recv() {
                if matches!(m, ServerMsg::DeviceDecisionCard { .. }) {
                    out.push(m);
                }
            }
            out
        }
    }

    /// A hub with the work host connected (its uplink's channel is returned too).
    fn hub_with_work() -> (
        tempfile::TempDir,
        Arc<DeviceHub>,
        mpsc::UnboundedReceiver<crate::ipc::uplink_wire::UplinkFrame>,
    ) {
        let (dir, hub) = hub();
        let (tx, rx) = mpsc::unbounded_channel();
        hub.router().register(WORK, Egress::Work, tx);
        hub.host_connected(WORK);
        list_tags(&hub, &[CARD_TAG]);
        (dir, hub, rx)
    }

    /// The work host publishes its registry listing `tags`, and nothing else.
    fn list_tags(hub: &DeviceHub, tags: &[&str]) {
        let focuses = tags
            .iter()
            .map(|tag| {
                serde_json::from_value(serde_json::json!({
                    "tag": tag, "display_name": "d", "agent_name": "cody", "is_built_in": false,
                }))
                .unwrap()
            })
            .collect();
        let msg = ServerMsg::FocusRegistryUpdated {
            focuses,
            host: Some(WORK.into()),
        };
        hub.router().observe_published(WORK, &msg);
        hub.registry_published(WORK, &msg);
    }

    #[test]
    fn a_work_hosts_card_is_written_only_to_accepted_act_iphones_and_ipads() {
        let (_d, hub, _up) = hub_with_work();
        let (tx, mut broadcast_rx) = broadcast::channel(64);
        hub.set_broadcast(tx);
        let (phone, phone_key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let (pad, pad_key) = act_device(&hub, "Pad", DeviceKind::Ipad);
        let (unaccepted, _) = act_device(&hub, "Unaccepted", DeviceKind::Iphone);
        let (elsewhere, elsewhere_key) = act_device(&hub, "Elsewhere", DeviceKind::Iphone);
        let (stale, _) = act_device(&hub, "Stale", DeviceKind::Iphone);
        let no_act = hub
            .registry()
            .redeem("No Act", DeviceKind::Iphone, None, None)
            .unwrap()
            .device_id;
        let mut lines: Vec<(&str, Line)> = [
            ("phone", &phone),
            ("pad", &pad),
            ("unaccepted", &unaccepted),
            ("elsewhere", &elsewhere),
            ("stale", &stale),
            ("no act", &no_act),
        ]
        .into_iter()
        .map(|(n, id)| (n, connect(&hub, id)))
        .collect();

        // The work host accepts the phone and the pad (and reports a key the
        // stale one no longer holds, and a device that holds no Act at all).
        host_accepts_report(
            &hub,
            WORK,
            Egress::Work,
            &[
                (&phone, &phone_key),
                (&pad, &pad_key),
                (&stale, "AAAAAAAAAAAAAAAA"),
                (&no_act, "BBBBBBBBBBBBBBBB"),
            ],
        );
        // A personal host accepting another device is not this host's acceptance.
        let (personal_tx, _personal_rx) = mpsc::unbounded_channel();
        hub.router().register("kobe", Egress::Personal, personal_tx);
        host_accepts_report(
            &hub,
            "kobe",
            Egress::Personal,
            &[(&elsewhere, &elsewhere_key)],
        );

        assert!(hub.accept_decision_card(&work_record(), card()));

        assert_eq!(hub.work_cards_held(), 1);
        for (name, line) in &mut lines {
            let wanted = matches!(*name, "phone" | "pad");
            let got = line.cards();
            assert_eq!(got.len(), usize::from(wanted), "{name}: {got:?}");
            if wanted {
                assert!(
                    matches!(&got[0], ServerMsg::DeviceDecisionCard { request_id, prompt, .. }
                        if request_id == REQUEST && prompt == PROMPT)
                );
            }
        }
        for (device, wanted) in [
            (&phone, true),
            (&pad, true),
            (&unaccepted, false),
            (&elsewhere, false),
            (&stale, false),
            (&no_act, false),
        ] {
            assert_eq!(
                hub.work_card_delivered(WORK, REQUEST, device),
                wanted,
                "{device}"
            );
        }
        // Another request id was never written to anyone.
        assert!(!hub.work_card_delivered(WORK, "22222222-2222-4222-8222-222222222222", &phone));
        // The broadcast channel (the push engine's feed) never carried it.
        while let Ok(m) = broadcast_rx.try_recv() {
            assert!(
                !matches!(m, ServerMsg::DeviceDecisionCard { .. }),
                "a card on the broadcast channel: {m:?}"
            );
        }
    }

    #[test]
    fn a_watch_holding_act_is_never_written_a_work_hosts_card() {
        let (_d, hub, _up) = hub_with_work();
        let (watch, key) = act_device(&hub, "Watch", DeviceKind::Watch);
        let mut line = connect(&hub, &watch);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&watch, &key)]);
        assert!(hub.host_accepts_decisions(WORK, &watch));

        assert!(hub.accept_decision_card(&work_record(), card()));

        assert!(line.cards().is_empty(), "a watch is never written a card");
        assert!(!hub.work_card_delivered(WORK, REQUEST, &watch));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _guard = hub.attach_sender(&watch, tx);
        while let Ok(m) = rx.try_recv() {
            assert!(!matches!(m, ServerMsg::DeviceDecisionCard { .. }), "{m:?}");
        }
    }

    #[test]
    fn a_card_that_arrives_before_the_acceptance_is_written_when_the_host_reports_it() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let mut line = connect(&hub, &phone);

        assert!(hub.accept_decision_card(&work_record(), card()));
        assert!(line.cards().is_empty(), "not accepted yet");
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));

        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert_eq!(line.cards().len(), 1, "written when the host accepts it");
        assert!(hub.work_card_delivered(WORK, REQUEST, &phone));

        // A report that changes nothing does not write it again.
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(line.cards().is_empty());
    }

    #[test]
    fn a_card_is_written_only_while_the_host_lists_its_session() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        let mut line = connect(&hub, &phone);

        // The registry does not list the session yet: the card is held, unwritten.
        list_tags(&hub, &[]);
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert!(line.cards().is_empty(), "not listed");
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));
        assert_eq!(hub.work_cards_held(), 1);

        // Listed: written. Not listed any more (sensitive or protected): gone,
        // and a reconnect or a device accepted later is written nothing.
        list_tags(&hub, &[]);
        assert_eq!(hub.work_cards_held(), 0, "a registry without it drops it");
        assert!(hub.accept_decision_card(&work_record(), card()));
        list_tags(&hub, &[CARD_TAG]);
        assert_eq!(line.cards().len(), 1, "written once the host lists it");
        assert!(hub.work_card_delivered(WORK, REQUEST, &phone));

        list_tags(&hub, &["f-0a1b2c3e"]);
        assert_eq!(hub.work_cards_held(), 0);
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));
        let (tx, mut rx) = mpsc::unbounded_channel();
        hub.deliver_work_cards(None, Some((&phone, &tx)));
        assert!(rx.try_recv().is_err(), "a reconnect: nothing");
        let (other, other_key) = act_device(&hub, "Other", DeviceKind::Iphone);
        let mut other_line = connect(&hub, &other);
        host_accepts_report(
            &hub,
            WORK,
            Egress::Work,
            &[(&phone, &key), (&other, &other_key)],
        );
        assert!(
            other_line.cards().is_empty(),
            "accepted afterwards: nothing"
        );
    }

    #[test]
    fn a_card_listed_by_the_registry_but_unlisted_by_unpublishing_is_not_answerable() {
        // The primary-side check holds even if the registry frame that would
        // have dropped the card was lost: the router's own view is consulted
        // when a card is written and when `you_may_answer` is judged.
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        let _line = connect(&hub, &phone);
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert!(hub.work_card_delivered(WORK, REQUEST, &phone));
        // Only the router hears of it (the hub's drop did not run).
        hub.router().observe_published(
            WORK,
            &ServerMsg::FocusRegistryUpdated {
                focuses: vec![],
                host: Some(WORK.into()),
            },
        );
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));
    }

    #[test]
    fn the_last_acceptance_withdrawn_takes_the_held_cards() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert_eq!(hub.work_cards_held(), 1);
        host_accepts_report(&hub, WORK, Egress::Work, &[]);
        assert_eq!(hub.work_cards_held(), 0);
    }

    #[test]
    fn a_withdrawn_acceptance_is_no_longer_an_acceptance_for_decisions() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let _line = connect(&hub, &phone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert!(hub.host_accepts_decisions(WORK, &phone));

        host_accepts_report(&hub, WORK, Egress::Work, &[]);
        assert!(!hub.host_accepts_decisions(WORK, &phone));
    }

    #[test]
    fn a_newer_card_for_the_same_request_is_the_one_held_and_written() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let mut line = connect(&hub, &phone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);

        assert!(hub.accept_decision_card(&work_record(), card()));
        let newer = card_where(|m| {
            if let ServerMsg::DeviceDecisionCard { prompt, .. } = m {
                *prompt = "Which cache should it target?".into();
            }
        });
        assert!(hub.accept_decision_card(&work_record(), newer));

        assert_eq!(hub.work_cards_held(), 1, "one per request");
        let got = line.cards();
        assert_eq!(got.len(), 2, "each version was written once: {got:?}");
        assert!(
            matches!(&got[1], ServerMsg::DeviceDecisionCard { prompt, .. }
            if prompt == "Which cache should it target?")
        );
    }

    #[test]
    fn a_device_that_connects_later_is_written_the_cards_it_may_have_and_a_stranger_none() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let (stranger, _) = act_device(&hub, "Stranger", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(hub.accept_decision_card(&work_record(), card()));

        // A connection made after the card arrived, through the real attach.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _guard = hub.attach_sender(&phone, tx);
        let mut got = vec![];
        while let Ok(m) = rx.try_recv() {
            got.push(m);
        }
        assert_eq!(
            got.iter()
                .filter(|m| matches!(m, ServerMsg::DeviceDecisionCard { .. }))
                .count(),
            1,
            "{got:?}"
        );
        assert!(hub.work_card_delivered(WORK, REQUEST, &phone));

        let (tx, mut rx) = mpsc::unbounded_channel();
        let _guard2 = hub.attach_sender(&stranger, tx);
        while let Ok(m) = rx.try_recv() {
            assert!(!matches!(m, ServerMsg::DeviceDecisionCard { .. }), "{m:?}");
        }
        assert!(!hub.work_card_delivered(WORK, REQUEST, &stranger));
    }

    #[test]
    fn a_resolved_decision_drops_its_card_and_it_is_not_replayed_to_a_reconnect() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        let mut line = connect(&hub, &phone);
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert_eq!(line.cards().len(), 1);

        hub.forget_work_card(WORK, REQUEST);

        assert_eq!(hub.work_cards_held(), 0);
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _guard = hub.attach_sender(&phone, tx);
        while let Ok(m) = rx.try_recv() {
            assert!(!matches!(m, ServerMsg::DeviceDecisionCard { .. }), "{m:?}");
        }
    }

    #[test]
    fn a_card_is_dropped_at_its_deadline_and_never_written_after_it() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        let (laggard, laggard_key) = act_device(&hub, "Laggard", DeviceKind::Iphone);
        let _phone_line = connect(&hub, &phone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        let soon = card_with(|_, _, d| *d = Some(Utc::now() + chrono::Duration::milliseconds(300)));
        assert!(hub.accept_decision_card(&work_record(), soon));
        assert_eq!(hub.work_cards_held(), 1);
        assert!(hub.work_card_delivered(WORK, REQUEST, &phone));

        std::thread::sleep(Duration::from_millis(450));

        assert_eq!(hub.work_cards_held(), 0, "gone at its deadline");
        assert!(!hub.work_card_delivered(WORK, REQUEST, &phone));
        // A device accepted only now is not written a card that has ended.
        let mut line = connect(&hub, &laggard);
        host_accepts_report(
            &hub,
            WORK,
            Egress::Work,
            &[(&phone, &key), (&laggard, &laggard_key)],
        );
        assert!(line.cards().is_empty());
    }

    #[test]
    fn a_lost_uplink_and_a_new_connection_of_the_host_each_drop_its_cards() {
        for how in ["the uplink ended", "the host connected again"] {
            let (_d, hub, _up) = hub_with_work();
            let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
            host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
            assert!(hub.accept_decision_card(&work_record(), card()));
            assert_eq!(hub.work_cards_held(), 1, "{how}");

            if how == "the uplink ended" {
                hub.host_disconnected(WORK);
            } else {
                hub.host_connected(WORK);
            }

            assert_eq!(hub.work_cards_held(), 0, "{how}");
            assert!(!hub.work_card_delivered(WORK, REQUEST, &phone), "{how}");
        }
    }

    #[test]
    fn a_card_that_is_not_in_shape_is_held_by_nobody_and_counted() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        let mut line = connect(&hub, &phone);
        let set = |f: fn(&mut ServerMsg)| card_where(f);
        let long_prompt = "p".repeat(4_001);
        let cases: Vec<(&str, ServerMsg)> = vec![
            (
                "another host's name",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { host, .. } = m {
                        *host = Some("kobe".into());
                    }
                }),
            ),
            (
                "no host",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { host, .. } = m {
                        *host = None;
                    }
                }),
            ),
            (
                "a real (not pseudonymous) tag",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { tag, .. } = m {
                        *tag = "cody-1".into();
                    }
                }),
            ),
            (
                "a short pseudonymous tag",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { tag, .. } = m {
                        *tag = "f-0a1b2c".into();
                    }
                }),
            ),
            (
                "an empty request id",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { request_id, .. } = m {
                        request_id.clear();
                    }
                }),
            ),
            (
                "a request id with spaces",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { request_id, .. } = m {
                        *request_id = "has spaces and text".into();
                    }
                }),
            ),
            (
                "a request id over 64 bytes",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { request_id, .. } = m {
                        *request_id = "r".repeat(65);
                    }
                }),
            ),
            (
                "stays_on_host claimed",
                set(|m| {
                    if let ServerMsg::DeviceDecisionCard { stays_on_host, .. } = m {
                        *stays_on_host = Some(DecisionStay::TooLong);
                    }
                }),
            ),
            (
                "five choices (stays on the host)",
                card_with(|c, _, _| {
                    *c = ["a", "b", "c", "d", "e"].into_iter().map(choice).collect();
                }),
            ),
            (
                "a hidden character in the prompt",
                card_with(|_, p, _| p.push('\u{200b}')),
            ),
            (
                "a prompt that is too long",
                card_with(|_, p, _| *p = long_prompt),
            ),
            ("no choices", card_with(|c, _, _| c.clear())),
            ("an empty choice id", card_with(|c, _, _| c[0].id.clear())),
            (
                "a choice id over 200 bytes",
                card_with(|c, _, _| c[0].id = "x".repeat(201)),
            ),
            (
                "a control character in a choice id",
                card_with(|c, _, _| c[0].id = "a\nb".into()),
            ),
            (
                "a deadline already past",
                card_with(|_, _, d| *d = Some(Utc::now() - chrono::Duration::seconds(1))),
            ),
        ];
        // Anything that is not a card is not held, though it is no card to count.
        assert!(!hub.accept_decision_card(&work_record(), ServerMsg::Pong));
        assert_eq!(hub.work_cards_held(), 0);
        let mut dropped = 0;
        for (what, msg) in cases {
            assert!(!hub.accept_decision_card(&work_record(), msg), "{what}");
            dropped += 1;
            assert_eq!(hub.card_drops(), dropped, "{what}: counted");
            assert_eq!(hub.work_cards_held(), 0, "{what}: held by nobody");
        }
        assert!(line.cards().is_empty(), "no device was written any of them");

        // A satellite that is not a work host cannot have a card held either.
        let personal = SatelliteRecord {
            name: WORK.into(),
            egress: Egress::Personal,
        };
        assert!(!hub.accept_decision_card(&personal, card()));
        assert_eq!(hub.card_drops(), dropped + 1);
        assert_eq!(hub.work_cards_held(), 0);

        // And the good one is taken afterwards: none of the above poisoned it.
        assert!(hub.accept_decision_card(&work_record(), card()));
        assert_eq!(line.cards().len(), 1);
    }

    #[test]
    fn a_card_with_no_deadline_and_with_exactly_four_choices_is_taken() {
        let (_d, hub, _up) = hub_with_work();
        let four = card_with(|c, _, d| {
            *c = ["a", "b", "c", "d"].into_iter().map(choice).collect();
            *d = None;
        });
        assert!(hub.accept_decision_card(&work_record(), four));
        assert_eq!(hub.work_cards_held(), 1);
    }

    #[test]
    fn a_work_host_accepts_a_device_for_decisions_and_for_nothing_else() {
        let (_d, hub, _up) = hub_with_work();
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        assert!(!hub.host_accepts_decisions(WORK, &phone));
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(hub.host_accepts_decisions(WORK, &phone));
        assert!(
            !hub.host_accepts(WORK, &phone),
            "sends, approvals and answers are never offered by a work host"
        );
    }

    #[test]
    fn a_host_that_is_not_connected_accepts_nobody_whatever_it_last_said() {
        let (_d, hub) = hub();
        let (tx, _rx) = mpsc::unbounded_channel();
        let conn = hub.router().register(WORK, Egress::Work, tx);
        let (phone, key) = act_device(&hub, "Phone", DeviceKind::Iphone);
        host_accepts_report(&hub, WORK, Egress::Work, &[(&phone, &key)]);
        assert!(hub.host_accepts_decisions(WORK, &phone));
        hub.router().unregister(WORK, conn);
        assert!(!hub.host_accepts_decisions(WORK, &phone));
    }

    // ── the build a device reported in its Hello ─────────────────────────────

    fn phone_build(commit: &str, dirty: bool) -> super::super::client_build::ClientBuild {
        super::super::client_build::ClientBuild {
            commit: commit.into(),
            date: "2026-12-10".into(),
            dirty,
        }
    }

    /// A hub whose `Devices` broadcasts can be read, with a paired iPhone.
    fn hub_with_phone() -> (
        tempfile::TempDir,
        Arc<DeviceHub>,
        String,
        broadcast::Receiver<ServerMsg>,
    ) {
        let (dir, hub) = hub();
        let (tx, rx) = broadcast::channel(64);
        hub.set_broadcast(tx);
        let phone = hub
            .registry()
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        (dir, hub, phone.device_id, rx)
    }

    /// The build the most recent `Devices` broadcast gives `device_id`.
    fn broadcast_build(
        rx: &mut broadcast::Receiver<ServerMsg>,
        device_id: &str,
    ) -> Option<super::super::client_build::ClientBuild> {
        let mut last = None;
        while let Ok(m) = rx.try_recv() {
            if let ServerMsg::Devices { devices, .. } = m {
                last = Some(devices);
            }
        }
        let devices = last.expect("a Devices broadcast");
        devices
            .iter()
            .find(|d| d.id == device_id)
            .unwrap_or_else(|| panic!("{device_id} is in the list"))
            .client_build
            .clone()
    }

    #[test]
    fn a_connected_devices_reported_build_is_carried_in_the_devices_list() {
        let (_d, hub, id, mut rx) = hub_with_phone();
        let _conn = hub.connected(&id);

        hub.note_client_build(&id, Some(phone_build("81f40b076db1", true)));

        assert_eq!(
            broadcast_build(&mut rx, &id),
            Some(phone_build("81f40b076db1", true))
        );
        assert_eq!(
            hub.client_build_of(&id),
            Some(phone_build("81f40b076db1", true))
        );
    }

    #[test]
    fn a_connected_device_that_reported_no_build_carries_none() {
        let (_d, hub, id, mut rx) = hub_with_phone();
        let _conn = hub.connected(&id);

        hub.note_client_build(&id, None);

        assert_eq!(broadcast_build(&mut rx, &id), None);
        assert_eq!(hub.client_build_of(&id), None);
    }

    #[test]
    fn a_later_hello_without_a_build_forgets_the_earlier_one() {
        let (_d, hub, id, mut rx) = hub_with_phone();
        let _conn = hub.connected(&id);
        hub.note_client_build(&id, Some(phone_build("81f40b076db1", false)));

        hub.note_client_build(&id, None);

        assert_eq!(broadcast_build(&mut rx, &id), None);
        assert_eq!(hub.client_build_of(&id), None);
    }

    #[test]
    fn a_device_that_is_not_connected_carries_no_build_in_the_list() {
        let (_d, hub, id, mut rx) = hub_with_phone();
        hub.note_client_build(&id, Some(phone_build("81f40b076db1", false)));

        assert_eq!(
            broadcast_build(&mut rx, &id),
            None,
            "a build is shown for a connected device only"
        );
    }

    #[test]
    fn a_build_is_forgotten_when_the_devices_last_connection_drops() {
        let (_d, hub, id, mut rx) = hub_with_phone();
        let first = hub.connected(&id);
        let second = hub.connected(&id);
        hub.note_client_build(&id, Some(phone_build("81f40b076db1", false)));

        drop(first);
        assert_eq!(
            hub.client_build_of(&id),
            Some(phone_build("81f40b076db1", false)),
            "still connected on the other socket"
        );
        assert_eq!(
            broadcast_build(&mut rx, &id),
            Some(phone_build("81f40b076db1", false))
        );

        drop(second);
        assert_eq!(hub.client_build_of(&id), None, "no connection, no build");
        assert_eq!(broadcast_build(&mut rx, &id), None);

        // Connecting again does not bring the old build back.
        let _again = hub.connected(&id);
        assert_eq!(hub.client_build_of(&id), None);
        assert_eq!(broadcast_build(&mut rx, &id), None);
    }

    #[test]
    fn each_device_has_its_own_build() {
        let (_d, hub, a, mut rx) = hub_with_phone();
        let b = hub
            .registry()
            .redeem("iPad", DeviceKind::Ipad, None, None)
            .unwrap()
            .device_id;
        let _ca = hub.connected(&a);
        let _cb = hub.connected(&b);

        hub.note_client_build(&a, Some(phone_build("aaaaaaaaaaaa", false)));
        hub.note_client_build(&b, Some(phone_build("bbbbbbbbbbbb", true)));

        assert_eq!(
            hub.client_build_of(&a),
            Some(phone_build("aaaaaaaaaaaa", false))
        );
        assert_eq!(
            hub.client_build_of(&b),
            Some(phone_build("bbbbbbbbbbbb", true))
        );
        assert_eq!(
            broadcast_build(&mut rx, &a),
            Some(phone_build("aaaaaaaaaaaa", false))
        );
    }

    /// The primary's `ActHub` answer is the hub's own record, so it is what the
    /// forwarded Act frame carries.
    #[test]
    fn the_act_hub_names_the_build_the_device_reported_to_this_primary() {
        use crate::ipc::act::primary::ActHub;
        let (_d, hub, id, _rx) = hub_with_phone();
        let _conn = hub.connected(&id);
        assert_eq!(ActHub::client_build(&*hub, &id), None);

        hub.note_client_build(&id, Some(phone_build("81f40b076db1", false)));

        assert_eq!(
            ActHub::client_build(&*hub, &id),
            Some(phone_build("81f40b076db1", false))
        );
        assert_eq!(ActHub::client_build(&*hub, "someone-else"), None);
    }

    #[test]
    fn a_device_connection_cap_counts_and_releases() {
        let (_d, hub) = hub();
        let first = hub.try_connected("dev_a", 1).expect("the first");
        assert!(hub.try_connected("dev_a", 1).is_none(), "over the cap");
        assert!(hub.try_connected("dev_b", 1).is_some(), "another device");
        drop(first);
        assert!(hub.try_connected("dev_a", 1).is_some(), "a freed place");
    }

    #[tokio::test]
    async fn a_revoke_that_cannot_be_saved_tells_the_operator() {
        let (dir, hub) = hub();
        let phone = hub
            .registry()
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        // Saving needs `devices.json.tmp`; a directory there makes every save fail.
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let handled = hub.dispatch(
            &ClientMsg::DeviceRevoke {
                request_id: "r1".into(),
                device: phone.device_id.clone(),
            },
            PeerTrust::LocalOther,
            None,
            "admin",
            &tx,
        );
        assert_eq!(handled, Dispatched::Handled);
        match rx.recv().await.unwrap() {
            ServerMsg::DeviceAdminError { request_id, reason } => {
                assert_eq!(request_id, "r1");
                assert_eq!(reason, "not_saved");
            }
            other => panic!("the operator was told {other:?}, not that the revoke is not durable"),
        }
        // The revoke is still in effect for this run.
        assert_eq!(
            hub.registry().validate(&phone.token),
            crate::ipc::devices::TokenCheck::Revoked
        );
        assert_eq!(
            hub.registry().revoke("ghost", RevokedBy::Operator),
            Err(RevokeError::Unknown)
        );
    }

    #[tokio::test]
    async fn a_redeem_that_cannot_be_saved_reports_failure_to_the_issuer() {
        let (dir, hub) = hub();
        let (tx, mut rx) = mpsc::unbounded_channel();
        hub.dispatch(
            &ClientMsg::DevicePairStart {
                request_id: "p1".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
            PeerTrust::LocalOther,
            None,
            "admin",
            &tx,
        );
        let started = match rx.recv().await.unwrap() {
            ServerMsg::DevicePairing { code, .. } => code,
            other => panic!("expected a code, got {other:?}"),
        };
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();

        let reply = hub.pair(7, &started, "Phone", DeviceKind::Iphone, false, false);
        assert!(matches!(reply, ServerMsg::PairRefused { .. }), "{reply:?}");
        let heard = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("the issuer was told nothing and would wait for ever");
        match heard.unwrap() {
            ServerMsg::DevicePairOutcome { outcome, .. } => {
                assert_eq!(outcome, crate::ipc::devices::PairOutcomeKind::Failed);
            }
            other => panic!("the issuer heard {other:?}"),
        }
    }

    fn rename_msg(device: &str, name: &str) -> ClientMsg {
        ClientMsg::DeviceRename {
            request_id: "n1".into(),
            device: device.into(),
            name: name.into(),
        }
    }

    #[tokio::test]
    async fn a_rename_answers_the_asker_and_then_broadcasts_the_new_list() {
        let (_d, hub, id, mut broadcasts) = hub_with_phone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handled = hub.dispatch(
            &rename_msg("iphone", "Den phone"),
            PeerTrust::LocalOther,
            None,
            "admin",
            &tx,
        );
        assert_eq!(handled, Dispatched::Handled);
        match rx.try_recv().expect("an answer") {
            ServerMsg::DeviceRenamed {
                request_id,
                device_id,
                old_name,
                name,
            } => assert_eq!(
                (request_id, device_id, old_name, name),
                (
                    "n1".to_string(),
                    id.clone(),
                    "iPhone".to_string(),
                    "Den phone".to_string()
                )
            ),
            other => panic!("{other:?}"),
        }
        let mut listed = None;
        while let Ok(m) = broadcasts.try_recv() {
            if let ServerMsg::Devices { devices, .. } = m {
                listed = devices.into_iter().find(|d| d.id == id).map(|d| d.name);
            }
        }
        assert_eq!(listed.as_deref(), Some("Den phone"));
    }

    #[tokio::test]
    async fn each_refused_rename_says_why() {
        let (dir, hub) = hub();
        let reg = hub.registry();
        for (name, kind) in [
            ("iPhone", DeviceKind::Iphone),
            ("iPad", DeviceKind::Ipad),
            ("kobe", DeviceKind::Satellite),
        ] {
            reg.redeem(name, kind, None, None).unwrap();
        }
        let ask = |device: &str, name: &str| {
            let (tx, mut rx) = mpsc::unbounded_channel();
            hub.dispatch(
                &rename_msg(device, name),
                PeerTrust::LocalOther,
                None,
                "admin",
                &tx,
            );
            match rx.try_recv().expect("an answer") {
                ServerMsg::DeviceAdminError { request_id, reason } => {
                    assert_eq!(request_id, "n1");
                    reason
                }
                other => panic!("{device:?} to {name:?}: {other:?}"),
            }
        };
        assert_eq!(ask("nobody", "Den"), "unknown_device");
        assert_eq!(ask("iPhone", " "), "name_empty");
        assert_eq!(ask("iPhone", "ipad"), "name_taken");
        assert_eq!(ask("kobe", "sendai"), "rename_satellite");
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();
        assert_eq!(ask("iPhone", "Den"), "not_saved");
    }

    #[tokio::test]
    async fn a_satellite_renames_nothing_whatever_its_level() {
        for level in [
            SatelliteAdmin::ReadOnly,
            SatelliteAdmin::RevokeOnly,
            SatelliteAdmin::Full,
        ] {
            let (_d, hub, id, _broadcasts) = hub_with_phone();
            let sat = hub
                .registry()
                .redeem("kobe", DeviceKind::Satellite, Some(level), None)
                .unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            hub.dispatch(
                &rename_msg(&id, "Taken over"),
                PeerTrust::Satellite { admin: level },
                Some(&sat.device_id),
                "uplink",
                &tx,
            );
            while let Ok(m) = rx.try_recv() {
                assert!(!matches!(m, ServerMsg::DeviceRenamed { .. }), "{m:?}");
            }
            assert!(hub.registry().resolve("iPhone").is_ok(), "{level:?}");
            assert!(hub.registry().resolve("Taken over").is_err(), "{level:?}");
        }
    }
}
