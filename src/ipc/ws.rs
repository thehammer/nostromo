//! The WebSocket transport.
//!
//! One JSON message per text frame, the same `ClientMsg`/`ServerMsg` as the
//! Unix and TCP transports. A connection is admitted at the HTTP upgrade by its
//! `Authorization: Bearer <token>` header (never a query string):
//!
//! * **Paired** (a valid, unrevoked token): served by the ordinary
//!   `handle_client` loop under `PeerTrust::Paired`. The socket is bridged to
//!   it through an in-memory byte stream carrying the length-prefixed framing,
//!   so the Unix and TCP paths are untouched.
//! * **Pairing-only** (no header): may send `Hello`, any number of `PairCheck`
//!   and one `Pair`, for at most 60 seconds. Anything else is `Unauthorized`.
//! * **Rejected** (a header with an unknown or revoked token): the upgrade
//!   completes, the peer is sent `Unauthorized` and the socket is closed with
//!   code 4001, so a device can tell "this server refuses me" from "I can't
//!   reach the server".
//!
//! TLS and plaintext share the port, chosen by the first byte (`0x16` is TLS;
//! see `ipc::tls` and `docs/device-tls.md`). With `[devices] require_tls` on, a
//! plaintext connection from the network is answered HTTP 426 before any of
//! the above (never `Unauthorized` or 4001, which an older app reads as
//! "unpaired").

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{accept_hdr_async_with_config, WebSocketStream};
use tracing::{debug, info, warn};

use super::act::primary::ActHub;
use super::codec::read_frame;
use super::decisions::DecisionRegistry;
use super::device_hub::{DeviceHub, HubSlot};
use super::devices::{
    hash_token, DeviceStanding, KindTransport, RevokedBy, SatelliteAdmin, TokenCheck,
};
use super::peer::SensitiveTags;
use super::protocol::{ClientMsg, ServerMsg, MAX_FRAME_LEN, MIN_CLIENT_VERSION, PROTOCOL_VERSION};
use super::router::{
    ingest_from_satellite, Bucket, Router, SatelliteRecord, UplinkLimits, Verdict,
};
use super::server::{
    handle_client, purge_host_retained, HeldMotherJobs, PeerOrigin, RetainedCache, SatelliteLink,
    UplinkAdmission,
};
use super::session_manager::SessionManager;
use super::tls::{ListenerIo, Rewind, HTTP_426_TLS_REQUIRED};
use super::uplink_wire::{wrap_server_bytes, UplinkFrame};
use super::watch_http::{self, Route, WatchHttp};
use crate::terminal::TerminalManager;

/// Advertised in `Welcome.features` on every transport.
pub const FEATURE_WS: &str = "ws";
pub const FEATURE_PAIR: &str = "pair";
pub const FEATURE_DEVICES: &str = "devices";
/// A primary that lists connected satellites and routes reads to them.
pub const FEATURE_HOSTS: &str = "hosts";
/// A primary that accepts a satellite's uplink.
pub const FEATURE_UPLINK: &str = "uplink";

/// Close code for "this server refuses you" (revoked, unknown, not paired).
pub const CLOSE_UNAUTHORIZED: u16 = 4001;
/// Close code for "the token this connection was admitted with was replaced"
/// (a rotated token was first used over TLS). Never with an `Unauthorized`
/// frame: the device is still paired, under its new token.
pub const CLOSE_TOKEN_REPLACED: u16 = 4002;

/// The first byte of a TLS connection (a handshake record).
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

/// How long a pairing-only socket may stay open.
const PAIRING_SOCKET_LIFETIME: Duration = Duration::from_secs(60);

/// Unauthenticated upgrades allowed per source IP per window.
const UPGRADE_LIMIT: usize = 20;
const UPGRADE_WINDOW: Duration = Duration::from_secs(60);

/// How often a connected device's `last_seen_at` is persisted.
const TOUCH_EVERY: Duration = Duration::from_secs(60);

/// A pairing frame (`Hello`, `PairCheck`, `Pair`) is well under 1 KiB; a
/// pairing-only socket closes with 1009 on anything beyond a few KiB. (The
/// library's own limit is chosen at accept time, before the peer's trust is
/// known, so a message is buffered up to that limit before this check runs;
/// the unauthenticated-slot cap and the upgrade limiter bound how many
/// sockets can do so at once.)
pub const PAIRING_MAX_MESSAGE: usize = 4 * 1024;

/// Limits on connections that have not authenticated yet, and on devices.
#[derive(Debug, Clone)]
pub struct WsLimits {
    /// How long the HTTP upgrade may take, from accept to a complete handshake.
    pub handshake_timeout: Duration,
    /// Connections in the unauthenticated stage (handshake, or a pairing-only
    /// socket), all addresses together.
    pub max_unauthenticated: usize,
    /// The same, per source address (IPv6: per /64). Eight: a household has a
    /// handful of devices, so no honest address needs more at once, and a few
    /// addresses cannot hold the whole listener full (the upgrade limiter counts
    /// only completed handshakes, so a trickler reconnecting every
    /// `handshake_timeout` is bounded by this alone). A full cap refuses the
    /// newcomer; it does not evict the oldest unauthenticated socket.
    pub max_unauthenticated_per_ip: usize,
    /// Concurrent authenticated sockets of one device.
    pub max_sockets_per_device: usize,
    /// What the primary accepts from a satellite's uplink.
    pub uplink: UplinkLimits,
    /// How often an authenticated socket is sent a WebSocket ping.
    pub ping_every: Duration,
    /// How long an authenticated socket may go without answering one before it
    /// is closed with 1001 (going away): a phone that left the network without
    /// a close would otherwise hold its slot, and its queue, for ever.
    pub pong_timeout: Duration,
    /// How long a watch snapshot may take before it is abandoned (503).
    pub watch_snapshot_limit: Duration,
    /// How long a voice summary may take before it is abandoned (503).
    pub voice_summary_limit: Duration,
    /// The in-memory pipe a watch snapshot's session writes into, in bytes.
    pub watch_snapshot_buffer: usize,
    /// The longest a watch attach waits for the host's end of replay before it
    /// answers what arrived with `complete: false`.
    pub watch_attach_limit: Duration,
    /// The longest a watch action waits for its result before it answers
    /// `pending: true`.
    pub watch_act_limit: Duration,
    /// How long a watch's attach of a focus stays open after it last asked.
    pub watch_attach_lease: Duration,
}

impl Default for WsLimits {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            max_unauthenticated: 64,
            max_unauthenticated_per_ip: 8,
            max_sockets_per_device: 8,
            uplink: UplinkLimits::default(),
            ping_every: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(60),
            watch_snapshot_limit: watch_http::SNAPSHOT_LIMIT,
            voice_summary_limit: watch_http::VOICE_LIMIT,
            watch_snapshot_buffer: watch_http::SNAPSHOT_BUFFER,
            watch_attach_limit: watch_http::ATTACH_LIMIT,
            watch_act_limit: watch_http::ACT_LIMIT,
            watch_attach_lease: watch_http::ATTACH_LEASE,
        }
    }
}

/// Counts connections in the unauthenticated stage, globally and per address.
struct UnauthSlots {
    global: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    max_per_ip: usize,
}

/// A held slot; dropping it releases both counts.
pub(super) struct UnauthSlot {
    slots: Arc<UnauthSlots>,
    key: IpAddr,
    _permit: OwnedSemaphorePermit,
}

impl UnauthSlots {
    fn new(limits: &WsLimits) -> Arc<Self> {
        Arc::new(Self {
            global: Arc::new(Semaphore::new(limits.max_unauthenticated)),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip: limits.max_unauthenticated_per_ip,
        })
    }

    fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<UnauthSlot> {
        let key = ip_key(ip);
        let permit = Arc::clone(&self.global).try_acquire_owned().ok()?;
        let mut per_ip = self.per_ip.lock().unwrap();
        let n = per_ip.entry(key).or_insert(0);
        if *n >= self.max_per_ip {
            return None;
        }
        *n += 1;
        Some(UnauthSlot {
            slots: Arc::clone(self),
            key,
            _permit: permit,
        })
    }
}

impl Drop for UnauthSlot {
    fn drop(&mut self) {
        let mut per_ip = self.slots.per_ip.lock().unwrap();
        if let Some(n) = per_ip.get_mut(&self.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                per_ip.remove(&self.key);
            }
        }
    }
}

/// The key an address is limited under: IPv6 by its /64 (one subscriber or
/// host owns a whole /64, so per-address limits would be free to dodge).
fn ip_key(ip: IpAddr) -> IpAddr {
    match ip {
        // `::ffff:a.b.c.d` is the IPv4 peer `a.b.c.d` on a dual-stack socket.
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some() => {
            IpAddr::V4(v6.to_ipv4_mapped().expect("checked"))
        }
        IpAddr::V6(v6) => {
            let mut o = v6.octets();
            o[8..].fill(0);
            IpAddr::V6(Ipv6Addr::from(o))
        }
        v4 => v4,
    }
}

/// Everything `handle_client` needs, bundled for the accept loop.
pub(super) struct WsShared {
    pub tx: broadcast::Sender<ServerMsg>,
    pub seq: Arc<super::seq::SeqHub>,
    pub session_mgr: Arc<Mutex<SessionManager>>,
    pub perri_state_dir: std::path::PathBuf,
    pub decisions: Arc<Mutex<DecisionRegistry>>,
    pub retained: RetainedCache,
    pub held_mother_jobs: HeldMotherJobs,
    pub terminals: Arc<Mutex<TerminalManager>>,
    pub hub_slot: HubSlot,
}

/// Per-source-IP limit on upgrades that were not authenticated.
pub struct UpgradeLimiter {
    hits: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    limit: usize,
    window: Duration,
}

impl Default for UpgradeLimiter {
    fn default() -> Self {
        Self::new(UPGRADE_LIMIT, UPGRADE_WINDOW)
    }
}

impl UpgradeLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            hits: Mutex::new(HashMap::new()),
            limit,
            window,
        }
    }

    /// Is `ip` at the limit right now? Records nothing.
    pub fn over_limit(&self, ip: IpAddr, now: Instant) -> bool {
        let ip = ip_key(ip);
        let hits = self.hits.lock().unwrap();
        hits.get(&ip).is_some_and(|q| {
            q.iter()
                .filter(|t| now.duration_since(**t) < self.window)
                .count()
                >= self.limit
        })
    }

    /// Record an unauthenticated upgrade from `ip`; false once over the limit.
    pub fn allow(&self, ip: IpAddr, now: Instant) -> bool {
        let ip = ip_key(ip);
        let mut hits = self.hits.lock().unwrap();
        hits.retain(|_, q| {
            while q
                .front()
                .is_some_and(|t| now.duration_since(*t) >= self.window)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = hits.entry(ip).or_default();
        if q.len() >= self.limit {
            return false;
        }
        q.push_back(now);
        true
    }
}

enum Admission {
    /// The device id, and the hash of the token it was admitted with.
    Paired(String, String),
    PairingOnly,
    Rejected(&'static str),
}

/// The bearer token in an upgrade request, if any.
fn bearer(req: &Request) -> Option<&str> {
    let value = req.headers().get("authorization")?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then_some(token.trim())
        .filter(|t| !t.is_empty())
}

fn forbidden() -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(403)
        .body(None)
        .expect("a static response")
}

fn too_many_requests() -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(429)
        .body(None)
        .expect("a static response")
}

/// A bound WebSocket listener and the device hub behind it.
pub struct WsSetup {
    pub listener: TcpListener,
    pub hub: Arc<DeviceHub>,
    pub bound: std::net::SocketAddr,
    pub pair_host: String,
}

/// Bind the WebSocket listener and load the device registry. An error here
/// (a busy port, an unreadable `devices.json`) is for the daemon to log and
/// carry on without device features, never to die of.
pub async fn setup_listener(
    config: &crate::config::Config,
    addr: std::net::SocketAddr,
    devices_path: std::path::PathBuf,
) -> Result<WsSetup> {
    use anyhow::Context;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding WebSocket listener at {addr}"))?;
    let bound = listener.local_addr()?;
    let pair_host = config.resolve_pair_host(bound);
    let registry = super::devices::DeviceRegistry::load(devices_path)
        .context("loading the device registry")?;
    let hub = DeviceHub::new(
        Arc::new(registry),
        super::pairing::PAIRING_TTL,
        pair_host.clone(),
        bound.port(),
    );
    hub.set_bound(bound);
    Ok(WsSetup {
        listener,
        hub,
        bound,
        pair_host,
    })
}

pub(super) async fn accept_loop_ws(
    listener: TcpListener,
    hub: Arc<DeviceHub>,
    shared: WsShared,
    limits: WsLimits,
) -> Result<()> {
    let shared = Arc::new(shared);
    let limiter = Arc::new(UpgradeLimiter::default());
    let watch = Arc::new(WatchHttp::new(&limits));
    let slots = UnauthSlots::new(&limits);
    let limits = Arc::new(limits);
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                // Over the cap: drop the socket without reading a byte.
                let Some(slot) = slots.try_acquire(addr.ip()) else {
                    debug!(%addr, "WebSocket connection refused: too many unauthenticated connections");
                    continue;
                };
                let (hub, shared, limiter, limits, watch) = (
                    Arc::clone(&hub),
                    Arc::clone(&shared),
                    Arc::clone(&limiter),
                    Arc::clone(&limits),
                    Arc::clone(&watch),
                );
                tokio::spawn(async move {
                    if let Err(e) =
                        serve(stream, addr.ip(), slot, hub, shared, limiter, watch, limits).await
                    {
                        debug!(%addr, "WebSocket client ended: {e:#}");
                    }
                });
            }
            Err(e) => warn!("WebSocket accept error: {e}"),
        }
    }
}

fn ws_config() -> WebSocketConfig {
    // Roomy enough that an oversize message reaches us (and is closed with
    // 1009 by our own check) rather than failing inside the library.
    WebSocketConfig {
        max_message_size: Some(MAX_FRAME_LEN * 2),
        max_frame_size: Some(MAX_FRAME_LEN * 2),
        ..WebSocketConfig::default()
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    stream: TcpStream,
    ip: IpAddr,
    slot: UnauthSlot,
    hub: Arc<DeviceHub>,
    shared: Arc<WsShared>,
    limiter: Arc<UpgradeLimiter>,
    watch: Arc<WatchHttp>,
    limits: Arc<WsLimits>,
) -> Result<()> {
    // One deadline for the whole of what is not yet authenticated: deciding
    // where the connection goes, the TLS handshake, and then the WebSocket
    // handshake (or the HTTP request). The unauthenticated slot is held
    // throughout.
    let deadline = tokio::time::Instant::now() + limits.handshake_timeout;
    let timed_out = || anyhow::anyhow!("the WebSocket handshake timed out");
    // TLS or plaintext, on the first byte. Nothing is consumed by the look.
    let mut first = [0u8; 1];
    let n = tokio::time::timeout_at(deadline, stream.peek(&mut first))
        .await
        .map_err(|_| timed_out())??;
    let (io, route) =
        if n == 1 && first[0] == TLS_HANDSHAKE_RECORD {
            // No identity loaded: TLS is not served (never a plaintext answer).
            let Some(tls) = hub.tls() else {
                return Ok(());
            };
            // A handshake costs the server a key agreement and a signature: an
            // address over the unauthenticated limit is closed before it, and a
            // handshake that leads to no request is charged once (see below).
            if limiter.over_limit(ip, Instant::now()) {
                return Ok(());
            }
            let charge = || {
                let _ = limiter.allow(ip, Instant::now());
            };
            let mut accepted =
                match tokio::time::timeout_at(deadline, tls.acceptor().accept(stream)).await {
                    Ok(Ok(accepted)) => accepted,
                    Ok(Err(_)) => {
                        charge();
                        anyhow::bail!("the TLS handshake failed");
                    }
                    Err(_) => {
                        charge();
                        return Err(timed_out());
                    }
                };
            // The same routing as plaintext, on the decrypted head, which is read
            // (not peeked) and given back first by the `Rewind`.
            let (route, head) =
                match tokio::time::timeout_at(deadline, watch_http::route_buffered(&mut accepted))
                    .await
                {
                    Ok(Ok(routed)) => routed,
                    // Never the error's text: it is rustls's or the peer's.
                    Ok(Err(_)) => {
                        charge();
                        anyhow::bail!("the TLS connection ended before a request");
                    }
                    Err(_) => {
                        charge();
                        return Err(timed_out());
                    }
                };
            (
                ListenerIo::Tls(Box::new(Rewind::new(head, accepted))),
                route,
            )
        } else {
            // `require_tls`: plaintext from the network is answered 426, before any
            // upgrade or routing, with or without a token (never looked at).
            if hub.refuses_plaintext_from(ip) {
                refuse_plaintext(stream, ip, &limiter, deadline).await;
                return Ok(());
            }
            // A request for a watch path (`/v1/watch/…`, no `Upgrade`) is HTTP;
            // every other connection is decided on its first bytes and goes to the
            // WebSocket handshake exactly as before. Nothing is consumed by the look.
            let route = tokio::time::timeout_at(deadline, watch_http::route(&stream))
                .await
                .map_err(|_| timed_out())??;
            (ListenerIo::Plain(stream), route)
        };
    let secure = io.is_secure();
    if route == Route::Http {
        return watch_http::serve_http(io, ip, slot, hub, shared, limiter, watch, deadline).await;
    }
    let admission: Arc<Mutex<Option<Admission>>> = Arc::new(Mutex::new(None));
    let decided_slot = Arc::clone(&admission);
    let registry = Arc::clone(hub.registry());
    let presenter = Arc::clone(&hub);
    let charged = Arc::new(AtomicBool::new(false));
    let charged_in_callback = Arc::clone(&charged);
    let upgrade_limiter = Arc::clone(&limiter);
    #[allow(clippy::result_large_err)] // the callback's `ErrorResponse` is fixed by tungstenite
    let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        charged_in_callback.store(true, Ordering::SeqCst);
        // Browsers always send `Origin` on a WebSocket upgrade and native apps
        // never do: refuse a page that tries to reach this port.
        if req.headers().contains_key("origin") {
            return Err(forbidden());
        }
        let token = bearer(req);
        // The per-address limit comes first: an address over it is answered 429
        // before the token is looked at, so a blocked address presenting a
        // replaced token writes and broadcasts nothing. Only a connection that
        // is not authenticated counts against it (below).
        if upgrade_limiter.over_limit(ip, Instant::now()) {
            return Err(too_many_requests());
        }
        let decided = match token.map(|t| presenter.present_token(t, secure, Some(ip))) {
            // A watch's token is for the HTTP path only: no live session. A kind
            // with no transport at all (an Apple TV, an unknown kind) is turned
            // away by `DeviceRegistry::admit`, which reads the same table.
            Some(TokenCheck::Active { id })
                if registry.kind_of(&id).is_some_and(|k| {
                    matches!(
                        k.rules().transport,
                        KindTransport::WatchHttp | KindTransport::TvHttp
                    )
                }) =>
            {
                Admission::Rejected("not_paired")
            }
            Some(TokenCheck::Active { id }) => {
                Admission::Paired(id, hash_token(token.unwrap_or_default()))
            }
            Some(TokenCheck::Revoked) => Admission::Rejected("revoked"),
            Some(TokenCheck::Unknown) => Admission::Rejected("unknown"),
            None => Admission::PairingOnly,
        };
        if !matches!(decided, Admission::Paired(..)) && !upgrade_limiter.allow(ip, Instant::now()) {
            return Err(too_many_requests());
        }
        *decided_slot.lock().unwrap() = Some(decided);
        Ok(resp)
    };
    // A client that opens the socket and says nothing (or trickles bytes) must
    // not hold a task and a descriptor for ever.
    let ws = tokio::time::timeout_at(
        deadline,
        accept_hdr_async_with_config(io, callback, Some(ws_config())),
    )
    .await;
    // A TLS handshake that ended without a request reaching the callback (a
    // bare handshake, or a head that never completed) is charged here, once.
    let ws = match ws {
        Ok(Ok(ws)) => ws,
        failed => {
            if secure && !charged.load(Ordering::SeqCst) {
                let _ = limiter.allow(ip, Instant::now());
            }
            // Never the error's text: under TLS it is rustls's, and it may
            // quote what the peer sent.
            return Err(match failed {
                Ok(Err(_)) => anyhow::anyhow!("the WebSocket handshake failed"),
                _ => timed_out(),
            });
        }
    };
    let admitted = admission.lock().unwrap().take();
    match admitted {
        Some(Admission::Paired(id, token_hash)) => {
            // Authenticated: no longer counted against the unauthenticated caps.
            drop(slot);
            run_paired(
                ws,
                id,
                token_hash,
                hub,
                shared,
                limits.max_sockets_per_device,
                limits.uplink.clone(),
                limits.handshake_timeout,
                (limits.ping_every, limits.pong_timeout),
                secure,
            )
            .await
        }
        Some(Admission::PairingOnly) => run_pairing_only(ws, hub, slot, secure).await,
        Some(Admission::Rejected(reason)) => {
            reject(ws, reason).await;
            Ok(())
        }
        None => Ok(()),
    }
}

/// Answer a plaintext connection 426 (`require_tls`). The request head is read
/// so the answer is not lost to a reset, but never parsed or logged: it may
/// carry a bearer token. Counted against the unauthenticated upgrade limiter;
/// an address over it is closed unanswered.
async fn refuse_plaintext(
    mut stream: TcpStream,
    ip: IpAddr,
    limiter: &UpgradeLimiter,
    deadline: tokio::time::Instant,
) {
    if !limiter.allow(ip, Instant::now()) {
        return;
    }
    let mut seen = 0usize;
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
    while seen <= watch_http::MAX_HEAD_BYTES {
        match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => {
                seen += n;
                // Only the last few bytes are kept, to find the blank line.
                tail.extend_from_slice(&chunk[..n]);
                if watch_http::head_end(&tail).is_some() {
                    break;
                }
                let keep = tail.len().saturating_sub(3);
                tail.drain(..keep);
            }
            _ => break,
        }
    }
    let _ = tokio::time::timeout_at(deadline, async {
        let _ = stream.write_all(HTTP_426_TLS_REQUIRED).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
        // Whatever else the client sent is read and dropped until it closes,
        // so the close is not a reset that could lose the answer.
        while matches!(stream.read(&mut chunk).await, Ok(n) if n > 0) {}
    })
    .await;
}

fn close_msg(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code: CloseCode::from(code),
        reason: reason.into(),
    }))
}

fn text(msg: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(msg).unwrap_or_default())
}

/// `Unauthorized { reason }`, then close 4001.
async fn reject(mut ws: WebSocketStream<ListenerIo>, reason: &str) {
    let _ = ws
        .send(text(&ServerMsg::Unauthorized {
            reason: reason.to_string(),
        }))
        .await;
    let _ = ws.send(close_msg(CLOSE_UNAUTHORIZED, "unauthorized")).await;
    let _ = ws.flush().await;
}

/// The close for a message that is not a clean text frame, if it is not one.
fn close_for_bad_frame(msg: &Message) -> Option<Message> {
    match msg {
        Message::Binary(_) => Some(close_msg(1003, "binary frames are not supported")),
        Message::Text(t) if t.len() > MAX_FRAME_LEN => Some(close_msg(1009, "frame too large")),
        _ => None,
    }
}

// ── pairing-only socket ───────────────────────────────────────────────────────

fn pairing_welcome(hub: &DeviceHub) -> ServerMsg {
    let mut features: Vec<String> = [FEATURE_WS, FEATURE_PAIR, FEATURE_DEVICES]
        .map(String::from)
        .to_vec();
    if hub.tls().is_some() {
        features.push(super::protocol::FEATURE_TLS.to_string());
    }
    ServerMsg::Welcome {
        protocol_version: PROTOCOL_VERSION,
        daemon_pid: std::process::id(),
        features,
        operator_nonce: None,
        enabled_agents: None,
        disabled_agents: None,
        seq_epoch: None,
        host: None,
    }
}

async fn run_pairing_only(
    mut ws: WebSocketStream<ListenerIo>,
    hub: Arc<DeviceHub>,
    _slot: UnauthSlot,
    secure: bool,
) -> Result<()> {
    let socket_id = hub.next_socket_id();
    let deadline = tokio::time::Instant::now() + PAIRING_SOCKET_LIFETIME;
    loop {
        let next = tokio::time::timeout_at(deadline, ws.next()).await;
        let frame = match next {
            Err(_) => {
                let _ = ws.send(close_msg(1000, "pairing window over")).await;
                return Ok(());
            }
            Ok(Some(Err(WsError::Capacity(_)))) => {
                let _ = ws.send(close_msg(1009, "frame too large")).await;
                return Ok(());
            }
            Ok(None) | Ok(Some(Err(_))) => return Ok(()),
            Ok(Some(Ok(frame))) => frame,
        };
        if let Some(close) = close_for_bad_frame(&frame) {
            let _ = ws.send(close).await;
            return Ok(());
        }
        if matches!(&frame, Message::Text(t) if t.len() > PAIRING_MAX_MESSAGE) {
            let _ = ws.send(close_msg(1009, "frame too large")).await;
            return Ok(());
        }
        let body = match frame {
            Message::Text(body) => body,
            Message::Close(_) => return Ok(()),
            _ => continue, // ping, pong
        };
        let reply = match serde_json::from_str::<ClientMsg>(&body) {
            Ok(ClientMsg::Hello {
                protocol_version, ..
            }) => {
                if protocol_version < MIN_CLIENT_VERSION {
                    let _ = ws
                        .send(text(&ServerMsg::Error {
                            message: format!(
                                "protocol version {protocol_version} < required {MIN_CLIENT_VERSION}"
                            ),
                        }))
                        .await;
                    return Ok(());
                }
                pairing_welcome(&hub)
            }
            Ok(ClientMsg::PairCheck { code, proof }) => {
                hub.pair_check(socket_id, &code, proof.as_deref())
            }
            Ok(ClientMsg::Pair {
                code,
                name,
                kind,
                replace,
            }) => {
                let reply = hub.pair(socket_id, &code, &name, kind, replace, secure);
                // One `Pair` per socket: reply, then close.
                let _ = ws.send(text(&reply)).await;
                let _ = ws.send(close_msg(1000, "done")).await;
                let _ = ws.flush().await;
                return Ok(());
            }
            _ => {
                let _ = ws
                    .send(text(&ServerMsg::Unauthorized {
                        reason: "not_paired".to_string(),
                    }))
                    .await;
                let _ = ws.send(close_msg(CLOSE_UNAUTHORIZED, "not paired")).await;
                let _ = ws.flush().await;
                return Ok(());
            }
        };
        if ws.send(text(&reply)).await.is_err() {
            return Ok(());
        }
    }
}

// ── paired socket ─────────────────────────────────────────────────────────────

/// What `run_paired` holds for a satellite's uplink: the record behind the
/// token, the rate limits, and the counters the router keeps.
struct UplinkSession {
    record: SatelliteRecord,
    snapshot: SatelliteAdmin,
    tags: SensitiveTags,
    limits: UplinkLimits,
    publish: Bucket,
    reply: Bucket,
    client: Bucket,
    act_reply: Bucket,
    /// Set by the handler once the `Hello` was accepted and the satellite is
    /// registered. Nothing it publishes or answers counts before that.
    admitted: Arc<UplinkAdmission>,
}

/// What reading one uplink frame decided.
enum Inbound {
    /// Hand this to `handle_client` (the satellite's own verb).
    Client(Box<ClientMsg>),
    /// Dealt with (admitted, or dropped and counted).
    Done,
    /// A `client` frame over the rate limit: tell the satellite, do not run it.
    Refused,
    /// Over the limit for the whole sustain window.
    Close,
}

impl UplinkSession {
    fn read(&mut self, body: &str, shared: &WsShared, hub: &DeviceHub, now: Instant) -> Inbound {
        let router = hub.router();
        let name = self.record.name.clone();
        let junk = |s: &mut Self, router: &Router| {
            router.drops.junk.fetch_add(1, Ordering::Relaxed);
            router.note_drop(&name, "envelope", "malformed or wrong direction");
            match s.publish.take(now) {
                Verdict::Close => Inbound::Close,
                _ => Inbound::Done,
            }
        };
        let frame = match serde_json::from_str::<UplinkFrame>(body) {
            Ok(f) if f.is_from_satellite() => f,
            _ => return junk(self, router),
        };
        router.touch(&name);
        match frame {
            UplinkFrame::Client { msg } => match self.client.take(now) {
                // A report of the devices this satellite accepts changes who may
                // be sent a card, which the very next frame (a card) is judged
                // by. It is applied here, in the order the satellite sent its
                // frames, and not by the handler task a `client` frame goes to
                // (a card could be judged first and dropped, and a satellite
                // counts it as sent).
                Verdict::Allow => match msg {
                    ClientMsg::DeviceAcceptancesReport { accepted }
                        if self.admitted.is_admitted() =>
                    {
                        hub.apply_uplink_report(&self.record, &accepted);
                        Inbound::Done
                    }
                    msg => Inbound::Client(Box::new(msg)),
                },
                Verdict::Drop => Inbound::Refused,
                Verdict::Close => Inbound::Close,
            },
            UplinkFrame::Publish { msg } => {
                let oversize = body.len() > self.limits.max_publish_bytes;
                match self.publish.take(now) {
                    Verdict::Close => return Inbound::Close,
                    Verdict::Drop => {
                        router.drops.publish.fetch_add(1, Ordering::Relaxed);
                        return Inbound::Done;
                    }
                    Verdict::Allow => {}
                }
                if !self.admitted.is_admitted() {
                    router.drops.unadmitted.fetch_add(1, Ordering::Relaxed);
                    return Inbound::Done;
                }
                if oversize {
                    router.drops.oversize.fetch_add(1, Ordering::Relaxed);
                    router.note_drop(
                        &name,
                        &Router::variant_of(&msg),
                        &format!(
                            "over the size cap ({} bytes, cap {})",
                            body.len(),
                            self.limits.max_publish_bytes
                        ),
                    );
                    return Inbound::Done;
                }
                match ingest_from_satellite(&self.record, msg, &self.tags) {
                    Ok(admitted) => {
                        router.observe_published(&name, &admitted);
                        if let ServerMsg::ChangesDeviceState { gate, .. } = &admitted {
                            let open = *gate == super::changes_device::ChangesGate::Open;
                            router.changes_published(&name, open);
                        }
                        hub.registry_published(&name, &admitted);
                        // The decision resolved, or its gate closed (the host stamped
                        // it again, `devices_may_answer` now false: the switch went
                        // off): a work host's card of it is gone.
                        match &admitted {
                            ServerMsg::DecisionResolved { request_id, .. }
                            | ServerMsg::DecisionRequest {
                                request_id,
                                devices_may_answer: false,
                                ..
                            } => hub.forget_work_card(&name, request_id),
                            _ => {}
                        }
                        let _ = shared.tx.send(admitted);
                    }
                    Err(why) => {
                        router.drops.publish.fetch_add(1, Ordering::Relaxed);
                        router.note_drop(&name, "publish", &format!("{why:?}"));
                    }
                }
                Inbound::Done
            }
            UplinkFrame::Reply { id, msg } => {
                match self.reply.take(now) {
                    Verdict::Close => return Inbound::Close,
                    Verdict::Drop => {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        return Inbound::Done;
                    }
                    Verdict::Allow => {}
                }
                if !self.admitted.is_admitted() {
                    router.drops.unadmitted.fetch_add(1, Ordering::Relaxed);
                    return Inbound::Done;
                }
                // A picture, or the reason there is none: the one reply that is
                // checked again before it goes anywhere (`accept_visual_reply`).
                if matches!(
                    msg,
                    ServerMsg::VisualData { .. } | ServerMsg::VisualUnavailable { .. }
                ) {
                    if let Err(why) =
                        router.accept_visual_reply(&self.record, &id, msg, now, &|device| {
                            hub.may_be_shown_pictures(device)
                        })
                    {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        router.note_drop(&name, "visual_reply", &format!("{why:?}"));
                    }
                    return Inbound::Done;
                }
                // A Perri review text: delivered to the one connection that asked,
                // re-checked against the device's standing now, never retained.
                if matches!(msg, ServerMsg::PerriReviewText { .. }) {
                    let host = self.record.name.clone();
                    if let Err(why) =
                        router.accept_perri_review_reply(&self.record, &id, msg, now, &|device| {
                            ActHub::act_key(hub, device).is_some()
                                && ActHub::host_accepts(hub, &host, device)
                        })
                    {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        router.note_drop(&name, "perri_review_reply", &format!("{why:?}"));
                    }
                    return Inbound::Done;
                }
                // What a new session can be started with: the same, for the one
                // connection that asked.
                if matches!(msg, ServerMsg::NewSessionOptions { .. }) {
                    let host = self.record.name.clone();
                    if let Err(why) =
                        router.accept_new_session_options(&self.record, &id, msg, now, &|device| {
                            ActHub::act_key(hub, device).is_some()
                                && ActHub::device_kind(hub, device)
                                    .is_some_and(|k| k.rules().may_start_sessions)
                                && ActHub::host_accepts(hub, &host, device)
                        })
                    {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        router.note_drop(&name, "new_session_reply", &format!("{why:?}"));
                    }
                    return Inbound::Done;
                }
                if let Err(why) = router.accept_routed_reply_for(
                    &self.record,
                    &id,
                    msg,
                    &self.tags,
                    now,
                    &|device| ActHub::act_key(hub, device).is_some(),
                    &|host, device| ActHub::host_accepts(hub, host, device),
                ) {
                    router.drops.reply.fetch_add(1, Ordering::Relaxed);
                    router.note_drop(&name, "reply", &format!("{why:?}"));
                }
                Inbound::Done
            }
            // Where a device action stands: only for an action outstanding for
            // this host, from a personal record (see `act::primary`).
            UplinkFrame::ActReply { msg } => {
                match self.act_reply.take(now) {
                    Verdict::Close => return Inbound::Close,
                    Verdict::Drop => {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        return Inbound::Done;
                    }
                    Verdict::Allow => {}
                }
                if !self.admitted.is_admitted() {
                    router.drops.unadmitted.fetch_add(1, Ordering::Relaxed);
                    return Inbound::Done;
                }
                // A work host's decision in full: held in memory and written to
                // the Act devices it accepts, never published.
                if matches!(msg, ServerMsg::DeviceDecisionCard { .. }) {
                    if !hub.accept_decision_card(&self.record, msg) {
                        router.note_drop(&name, "act_reply", "decision_card");
                    }
                    return Inbound::Done;
                }
                if let Err(why) = hub.act_router().accept_act_reply(hub, &self.record, msg) {
                    router.note_drop(&name, "act_reply", &format!("{why:?}"));
                }
                Inbound::Done
            }
            // A routed attach's opening replay is queued: completes a watch's
            // one-shot attach. Never a frame to anyone.
            UplinkFrame::ReplayEnd { id } => {
                match self.reply.take(now) {
                    Verdict::Close => return Inbound::Close,
                    Verdict::Drop => {
                        router.drops.reply.fetch_add(1, Ordering::Relaxed);
                        return Inbound::Done;
                    }
                    Verdict::Allow => {}
                }
                if !self.admitted.is_admitted() {
                    router.drops.unadmitted.fetch_add(1, Ordering::Relaxed);
                    return Inbound::Done;
                }
                if let Err(why) = router.accept_replay_end(&self.record, &id) {
                    router.drops.reply.fetch_add(1, Ordering::Relaxed);
                    router.note_drop(&name, "replay_end", &format!("{why:?}"));
                }
                Inbound::Done
            }
            // `is_from_satellite` filtered these above.
            UplinkFrame::Server { .. }
            | UplinkFrame::Request { .. }
            | UplinkFrame::Act { .. }
            | UplinkFrame::Look { .. } => Inbound::Done,
        }
    }
}

/// Is the `Hello` deadline still to be enforced? Only for an uplink, and only
/// until a `Hello` was accepted once: `is_admitted` is cleared again when the
/// handler unregisters the host, and the (long expired) deadline must not
/// re-arm then and close 1008 where the handler's end decides 1000 or 4001.
fn hello_deadline_armed(is_uplink: bool, admission: &UplinkAdmission) -> bool {
    is_uplink && !admission.was_admitted()
}

/// Wait for the next routed request, or for ever when this is not an uplink.
async fn next_request(
    rx: &mut Option<mpsc::UnboundedReceiver<UplinkFrame>>,
) -> Option<UplinkFrame> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Serve an authenticated device: bridge the socket to `handle_client` through
/// an in-memory stream that carries the codec's length-prefixed frames, and
/// watch the registry so a revoke closes this socket at once.
///
/// A satellite's token is served the same way, but its socket carries
/// `UplinkFrame` envelopes (see [`super::uplink_wire`]): its own verbs are
/// unwrapped into the bridge, what it publishes and the answers it gives to
/// routed reads go through the router's checks, and what the handler writes
/// is wrapped as `server`.
/// Write one frame, giving up after `limit`: a peer that stopped reading would
/// otherwise hold the socket's task (and its heartbeat with it) for ever once the
/// buffers fill. `false`: the frame did not go out and the socket is to be dropped.
async fn send_bounded<S>(sink: &mut S, msg: Message, limit: Duration) -> bool
where
    S: futures::Sink<Message> + Unpin,
{
    matches!(
        tokio::time::timeout(limit, sink.send(msg)).await,
        Ok(Ok(()))
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_paired(
    ws: WebSocketStream<ListenerIo>,
    device_id: String,
    token_hash: String,
    hub: Arc<DeviceHub>,
    shared: Arc<WsShared>,
    max_sockets: usize,
    uplink_limits: UplinkLimits,
    hello_timeout: Duration,
    (ping_every, pong_timeout): (Duration, Duration),
    secure: bool,
) -> Result<()> {
    // How it arrived is recorded only once it is admitted under the cap, before
    // the connect's touch writes it with `last_seen_at`.
    let Some(_conn) = hub.try_connected_over(&device_id, max_sockets, Some(secure)) else {
        let mut ws = ws;
        let _ = ws.send(close_msg(1008, "too many connections")).await;
        let _ = ws.flush().await;
        return Ok(());
    };
    info!(device = %device_id, "device connected");
    let registry = Arc::clone(hub.registry());
    hub.admission_gate().await;
    let mut epoch = registry.subscribe_epoch();
    epoch.borrow_and_update();
    // A promotion between the upgrade's token check and the subscription above
    // is not seen by the loop below (it only wakes on a later change): the same
    // close as the promotion's own, with no `Unauthorized`. Standing is checked
    // next, so a revoke still gets its own answer.
    if registry.standing(&device_id) == Some(DeviceStanding::Active)
        && !registry.is_current_token(&device_id, &token_hash)
    {
        let mut ws = ws;
        let _ = ws
            .send(close_msg(CLOSE_TOKEN_REPLACED, "token replaced"))
            .await;
        let _ = ws.flush().await;
        return Ok(());
    }
    // Revoked between the upgrade and now. Standing and kind are read in one
    // look (after the subscription above, so a level change after it is not
    // missed): a revoke between two reads must not admit a satellite as a phone.
    let Some(satellite) = registry.admit(&device_id) else {
        reject(ws, "revoked").await;
        return Ok(());
    };

    let (server_side, bridge_side) = tokio::io::duplex(256 * 1024);
    let (mut bridge_rd, mut bridge_wr) = tokio::io::split(bridge_side);
    let (mut sink, mut stream) = ws.split();

    let role_refused = Arc::new(AtomicBool::new(false));
    let admitted = Arc::new(UplinkAdmission::default());
    let (req_tx, req_rx) = mpsc::unbounded_channel::<UplinkFrame>();
    let (link, mut req_rx, mut uplink) = match &satellite {
        Some(info) => {
            let now = Instant::now();
            let session = UplinkSession {
                record: SatelliteRecord {
                    name: info.name.clone(),
                    egress: info.egress,
                },
                snapshot: info.admin,
                tags: shared.session_mgr.lock().unwrap().sensitive_tags(),
                publish: Bucket::new(
                    uplink_limits.publish_rate,
                    uplink_limits.publish_burst,
                    uplink_limits.sustain,
                    now,
                ),
                reply: Bucket::new(
                    uplink_limits.reply_rate,
                    uplink_limits.reply_burst,
                    uplink_limits.sustain,
                    now,
                ),
                client: Bucket::new(
                    uplink_limits.client_rate,
                    uplink_limits.client_burst,
                    uplink_limits.sustain,
                    now,
                ),
                act_reply: Bucket::new(
                    uplink_limits.act_reply_rate,
                    uplink_limits.act_reply_burst,
                    uplink_limits.sustain,
                    now,
                ),
                limits: uplink_limits,
                admitted: Arc::clone(&admitted),
            };
            (
                Some(SatelliteLink {
                    info: info.clone(),
                    req_tx: Some(req_tx),
                }),
                Some(req_rx),
                Some(session),
            )
        }
        None => (None, None, None),
    };

    let handler = tokio::spawn(handle_client(
        server_side,
        PeerOrigin::Ws {
            device_id: device_id.clone(),
            satellite: link,
            role_refused: Arc::clone(&role_refused),
            admitted: Arc::clone(&admitted),
            snapshot: false,
            secure,
            admitted_token: token_hash.clone(),
        },
        shared.seq.subscribe_counted(),
        shared.tx.clone(),
        Arc::clone(&shared.session_mgr),
        shared.perri_state_dir.clone(),
        Arc::clone(&shared.decisions),
        Arc::clone(&shared.retained),
        Arc::clone(&shared.held_mother_jobs),
        Arc::clone(&shared.terminals),
        Arc::clone(&shared.hub_slot),
        Arc::clone(&shared.seq),
    ));

    // `read_frame` is not cancel-safe: read whole frames in a task of their own.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(16);
    let reader = tokio::spawn(async move {
        while let Ok(frame) = read_frame(&mut bridge_rd).await {
            if out_tx.send(frame).await.is_err() {
                break;
            }
        }
    });

    let mut touch = tokio::time::interval(TOUCH_EVERY);
    touch.tick().await;
    // Heartbeat: a ping every `ping_every`; the socket is closed once no pong
    // has come for `pong_timeout`. Only a pong counts, so a peer that keeps
    // writing but never answers a ping is closed too.
    let mut heartbeat = tokio::time::interval(ping_every);
    heartbeat.tick().await;
    let mut last_pong = tokio::time::Instant::now();
    let mut closing: Option<Message> = None;
    // Why the connection ended, for the one line logged when it does.
    let mut why = "peer closed";
    // A satellite must get its `Hello` accepted in the time a WebSocket
    // handshake may take; a silent socket does not hold its slot for ever.
    let hello_deadline = tokio::time::sleep(hello_timeout);
    tokio::pin!(hello_deadline);
    // How the socket closes when the handler is done or the uplink was replaced.
    let ended = |registry: &super::devices::DeviceRegistry, refused: &AtomicBool| -> Message {
        if refused.load(Ordering::SeqCst) {
            return close_msg(CLOSE_UNAUTHORIZED, "unauthorized");
        }
        match registry.standing(&device_id) {
            Some(DeviceStanding::Revoked(_)) | None => {
                close_msg(CLOSE_UNAUTHORIZED, "unauthorized")
            }
            Some(DeviceStanding::Active) => close_msg(1000, "bye"),
        }
    };

    loop {
        tokio::select! {
            inbound = stream.next() => {
                let frame = match inbound {
                    None | Some(Ok(Message::Close(_))) => break,
                    Some(Err(WsError::Capacity(_))) => {
                        why = "frame too large";
                        closing = Some(close_msg(1009, "frame too large"));
                        break;
                    }
                    Some(Err(_)) => {
                        why = "connection error";
                        break;
                    }
                    Some(Ok(frame)) => frame,
                };
                if matches!(frame, Message::Pong(_)) {
                    last_pong = tokio::time::Instant::now();
                }
                if let Some(close) = close_for_bad_frame(&frame) {
                    why = "bad frame";
                    closing = Some(close);
                    break;
                }
                if let Message::Text(body) = frame {
                    // A satellite's frames are envelopes; a phone's are bare.
                    let body = match uplink.as_mut() {
                        None => body,
                        Some(session) => {
                            match session.read(&body, &shared, &hub, Instant::now()) {
                                Inbound::Done => continue,
                                Inbound::Refused => {
                                    let refusal = text(&ServerMsg::Error {
                                        message: "rate_limited".to_string(),
                                    });
                                    if let Message::Text(body) = refusal {
                                        let body = wrap_server_bytes(&body);
                                        if !send_bounded(&mut sink, Message::Text(body), pong_timeout).await {
                                            why = "write timed out";
                                            break;
                                        }
                                    }
                                    continue;
                                }
                                Inbound::Close => {
                                    why = "over the rate limit";
                                    closing = Some(close_msg(1008, "over the rate limit"));
                                    break;
                                }
                                Inbound::Client(msg) => match serde_json::to_string(&msg) {
                                    Ok(b) => b,
                                    Err(_) => continue,
                                },
                            }
                        }
                    };
                    let mut framed = Vec::with_capacity(4 + body.len());
                    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
                    framed.extend_from_slice(body.as_bytes());
                    if bridge_wr.write_all(&framed).await.is_err() {
                        why = "handler gone";
                        break;
                    }
                }
            }
            outbound = out_rx.recv() => {
                let Some(bytes) = outbound else {
                    // The handler is done (a clean exit, a refused role, or the device removed itself).
                    why = "closed by this host";
                    closing = Some(ended(&registry, &role_refused));
                    break;
                };
                let body = String::from_utf8_lossy(&bytes).into_owned();
                let body = if uplink.is_some() { wrap_server_bytes(&body) } else { body };
                if !send_bounded(&mut sink, Message::Text(body), pong_timeout).await {
                    why = "write timed out";
                    break;
                }
            }
            routed = next_request(&mut req_rx) => {
                let Some(frame) = routed else {
                    // The router let go of the channel: a newer uplink for the
                    // same host replaced this one, or this one is ending (the
                    // handler's last frames are still to be written).
                    req_rx = None;
                    let replaced = !role_refused.load(Ordering::SeqCst)
                        && satellite
                            .as_ref()
                            .is_some_and(|s| hub.router().is_connected(&s.name));
                    if replaced {
                        why = "replaced by a newer connection";
                        closing = Some(close_msg(1000, "replaced by a newer uplink"));
                        break;
                    }
                    continue;
                };
                let body = serde_json::to_string(&frame).unwrap_or_default();
                if !send_bounded(&mut sink, Message::Text(body), pong_timeout).await {
                    why = "write timed out";
                    break;
                }
            }
            changed = epoch.changed() => {
                if changed.is_err() {
                    why = "device registry closed";
                    break;
                }
                match registry.standing(&device_id) {
                    // Still paired, but this connection's token was replaced (a
                    // rotated token was first used over TLS): close it with no
                    // `Unauthorized`, so the device never reads it as unpaired.
                    Some(DeviceStanding::Active)
                        if !registry.is_current_token(&device_id, &token_hash) =>
                    {
                        why = "token replaced";
                        closing = Some(close_msg(CLOSE_TOKEN_REPLACED, "token replaced"));
                        break;
                    }
                    Some(DeviceStanding::Active) => {}
                    // The device removed itself: the handler says so, then closes.
                    Some(DeviceStanding::Revoked(RevokedBy::Device)) => {}
                    _ => {
                        let revoked = text(&ServerMsg::Unauthorized {
                            reason: "revoked".to_string(),
                        });
                        let revoked = match (&uplink, revoked) {
                            (Some(_), Message::Text(body)) => Message::Text(wrap_server_bytes(&body)),
                            (_, other) => other,
                        };
                        let _ = send_bounded(&mut sink, revoked, pong_timeout).await;
                        why = "revoked";
                        closing = Some(close_msg(CLOSE_UNAUTHORIZED, "unauthorized"));
                        break;
                    }
                }
                // `PeerTrust` is fixed after the `Hello`: a satellite whose level
                // changed reconnects and is admitted with the new one.
                if let Some(session) = &uplink {
                    let now = registry.satellite_info(&device_id).map(|r| r.admin);
                    if now.is_some_and(|level| level != session.snapshot) {
                        why = "level changed";
                        closing = Some(close_msg(1012, "level changed"));
                        break;
                    }
                }
            }
            _ = touch.tick() => registry.touch(&device_id),
            _ = heartbeat.tick() => {
                if last_pong.elapsed() >= pong_timeout {
                    why = "heartbeat timeout";
                    closing = Some(close_msg(1001, "no pong"));
                    break;
                }
                if !send_bounded(&mut sink, Message::Ping(Vec::new()), pong_timeout).await {
                    why = "heartbeat timeout";
                    break;
                }
            }
            _ = &mut hello_deadline, if hello_deadline_armed(uplink.is_some(), &admitted) => {
                why = "no hello";
                closing = Some(close_msg(1008, "no hello"));
                break;
            }
        }
    }

    // Names only, never content: who, what kind, and why it ended. Logged as the
    // socket loop ends, before the (unbounded) wait for the handler below.
    match &satellite {
        Some(sat) => info!(
            satellite = %sat.name,
            device = %device_id,
            reason = why,
            "satellite connection ended"
        ),
        None => info!(
            device = %device_id,
            name = %registry.name_of(&device_id).unwrap_or_default(),
            kind = %registry.kind_of(&device_id).map(|k| format!("{k:?}")).unwrap_or_default(),
            reason = why,
            "device connection ended"
        ),
    }
    if let Some(close) = closing {
        let _ = send_bounded(&mut sink, close, pong_timeout).await;
    }
    let _ = tokio::time::timeout(pong_timeout, async {
        let _ = sink.flush().await;
        let _ = sink.close().await;
    })
    .await;
    // End of the bridge: the handler reads EOF and cleans up.
    drop(bridge_wr);
    reader.abort();
    let _ = handler.await;
    // A frame read between the handler's own purge and this socket closing
    // may have been kept; with no uplink for the host now, drop it too.
    if let Some(sat) = &satellite {
        if !hub.router().is_connected(&sat.name) {
            let keep = super::server::keeps_perri_device(hub.registry(), &sat.name);
            purge_host_retained(&shared.retained, &sat.name, keep);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limiter_allows_twenty_a_minute_per_ip_and_forgets() {
        let limiter = UpgradeLimiter::default();
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..20 {
            assert!(limiter.allow(a, t0));
        }
        assert!(!limiter.allow(a, t0));
        assert!(limiter.allow(b, t0), "another address has its own budget");
        assert!(limiter.allow(a, t0 + Duration::from_secs(61)));
    }

    #[test]
    fn an_ipv6_address_is_limited_by_its_slash_64() {
        let limiter = UpgradeLimiter::new(2, Duration::from_secs(60));
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same_64: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let other_64: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        let t0 = Instant::now();
        assert!(limiter.allow(a, t0));
        assert!(limiter.allow(same_64, t0));
        assert!(!limiter.allow(a, t0), "the whole /64 shares one budget");
        assert!(limiter.allow(other_64, t0));
    }

    #[test]
    fn the_unauthenticated_slots_are_counted_per_slash_64_and_released() {
        let limits = WsLimits {
            max_unauthenticated: 10,
            max_unauthenticated_per_ip: 1,
            ..Default::default()
        };
        let slots = UnauthSlots::new(&limits);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same_64: IpAddr = "2001:db8:1:2::2".parse().unwrap();
        let held = slots.try_acquire(a).expect("the first");
        assert!(slots.try_acquire(same_64).is_none());
        drop(held);
        assert!(slots.try_acquire(same_64).is_some());
    }

    #[test]
    fn the_global_cap_alone_refuses_a_distinct_address_and_a_release_frees_it() {
        let limits = WsLimits {
            max_unauthenticated: 2,
            max_unauthenticated_per_ip: 2,
            ..Default::default()
        };
        let slots = UnauthSlots::new(&limits);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let c: IpAddr = "10.0.0.3".parse().unwrap();
        let held_a = slots.try_acquire(a).expect("first");
        let _held_b = slots.try_acquire(b).expect("second");
        assert!(
            slots.try_acquire(c).is_none(),
            "no address is over its own cap"
        );
        drop(held_a);
        assert!(slots.try_acquire(c).is_some());
    }

    #[test]
    fn an_ipv4_mapped_ipv6_peer_is_limited_as_its_ipv4_address() {
        let limiter = UpgradeLimiter::new(1, Duration::from_secs(60));
        let v4: IpAddr = "10.0.0.7".parse().unwrap();
        let mapped: IpAddr = "::ffff:10.0.0.7".parse().unwrap();
        let other: IpAddr = "::ffff:10.0.0.8".parse().unwrap();
        let t0 = Instant::now();
        assert!(limiter.allow(v4, t0));
        assert!(
            !limiter.allow(mapped, t0),
            "the same peer under another spelling"
        );
        assert!(
            limiter.allow(other, t0),
            "mapped peers do not share one /64"
        );
    }

    #[test]
    fn the_bearer_header_is_read_and_a_query_string_is_ignored() {
        let req = |uri: &str, auth: Option<&str>| {
            let mut b = tokio_tungstenite::tungstenite::http::Request::builder().uri(uri);
            if let Some(a) = auth {
                b = b.header("Authorization", a);
            }
            b.body(()).unwrap()
        };
        assert_eq!(bearer(&req("/", Some("Bearer abc"))), Some("abc"));
        assert_eq!(bearer(&req("/", Some("bearer abc"))), Some("abc"));
        assert_eq!(bearer(&req("/", Some("Basic abc"))), None);
        assert_eq!(bearer(&req("/", Some("Bearer "))), None);
        assert_eq!(bearer(&req("/?token=abc", None)), None);
    }

    #[test]
    fn the_hello_deadline_is_off_for_a_phone_and_once_a_hello_was_accepted_even_after_unregister() {
        let admission = UplinkAdmission::default();
        assert!(
            hello_deadline_armed(true, &admission),
            "an uplink awaiting its Hello"
        );
        assert!(
            !hello_deadline_armed(false, &admission),
            "a phone has no Hello deadline"
        );
        admission.admit();
        assert!(!hello_deadline_armed(true, &admission), "admitted");
        admission.release();
        assert!(
            !hello_deadline_armed(true, &admission),
            "released at unregister: the expired deadline must not re-arm"
        );
    }
}
