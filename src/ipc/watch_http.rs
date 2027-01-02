//! The watch's HTTP path, on the device listener's own port.
//!
//! A watchOS app may use HTTP(S) through `URLSession`, but WebSockets and every
//! other low-level connection are blocked for it, so a watch cannot speak the
//! phone's `ws://`. It talks plain HTTP to the **same listener and port**
//! (`ws::serve` peeks the request head and routes a `/v1/watch/…` request
//! here): no new port, no new bind, no new interface. Whatever can reach the
//! phone's `ws://` can reach this, and nothing else. Over TLS (`https://` on the
//! same port, `ipc::tls`) the decrypted request is routed and served exactly
//! the same; under `require_tls` a plaintext one never reaches this module.
//!
//! Two endpoints, HTTP/1.1, one request per connection (`Connection: close`),
//! JSON in and out, `Cache-Control: no-store`:
//!
//! * `POST /v1/watch/pair`: no token; redeems a pairing code as kind `watch`
//!   (never chosen by the client).
//! * `POST /v1/watch/snapshot`: a watch's token; one read-only snapshot of what
//!   the same device's WebSocket connect replay would carry, restricted to
//!   [`WATCH_SNAPSHOT_FRAMES`] and cut to what the watch reads.
//! * `POST /v1/watch/attach`: a watch's token; the routed attach a phone's
//!   `session_attach` with `approval_cards` gets, once, restricted to
//!   [`WATCH_ATTACH_FRAMES`] (cards, gate, stalls, questions; never a turn).
//! * `POST /v1/watch/act`: a watch's token; one Act verb of
//!   [`WATCH_ACT_VERBS`], through the same `DeviceHub::act_dispatch` a paired
//!   WebSocket device's verbs take, and the frames addressed to it.
//!
//! The parser is deliberately small and strict (this is a trust boundary, and
//! the request shape is fixed): ASCII only, CRLF line ends, no continuation
//! lines, no `Transfer-Encoding`, exactly one `Content-Length`. Nothing here
//! logs a body, a token, a code or a frame.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant as TokioInstant;
use tracing::{debug, info, warn};

use super::codec::{read_frame, write_frame};
use super::device_hub::DeviceHub;
use super::devices::{KindTransport, PairRefusedReason, TokenCheck};
use super::peer::{refuse_for_network, PeerTrust};
use super::protocol::{AttachRefusal, ClientMsg, ServerMsg, Topic};
use super::router::Routed;
use super::server::{handle_client, targeted_outbound, PeerOrigin};
use super::tls::ListenerIo;
use super::ws::{UnauthSlot, UpgradeLimiter, WsShared};
use crate::approvals::device::{card_fits_a_wrist, DenyOnly};

/// The longest request head (request line and headers) accepted.
pub const MAX_HEAD_BYTES: usize = 8 * 1024;
/// The longest request body accepted.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Authenticated reads (`/v1/watch/snapshot` and `/v1/watch/attach`
/// together) one watch may make in a minute.
pub const REQUESTS_PER_MINUTE: usize = 30;
/// Authenticated `/v1/watch/act` requests one watch may make in a minute: a
/// budget of its own, so polling can never make the watch's answer a 429.
pub const ACT_REQUESTS_PER_MINUTE: usize = 30;
/// Authenticated `/v1/voice/summary` requests one phone may make in a minute.
pub const VOICE_REQUESTS_PER_MINUTE: usize = 20;
/// How long a voice summary may take once its request is read: the app's whole
/// answer has about five seconds.
pub const VOICE_LIMIT: Duration = Duration::from_secs(5);
const WINDOW: Duration = Duration::from_secs(60);
/// How long a snapshot may take once its request is read: a safety net, never
/// how a snapshot is known to be complete (the session ending is).
pub(super) const SNAPSHOT_LIMIT: Duration = Duration::from_secs(30);
/// The in-memory pipe a snapshot's session writes into.
pub(super) const SNAPSHOT_BUFFER: usize = 256 * 1024;
/// The longest an attach waits for the host's end of replay: a ceiling, never
/// how an attach is known to be complete (the host's marker is). Past it, what
/// arrived is answered with `complete: false`.
pub const ATTACH_LIMIT: Duration = Duration::from_secs(5);
/// The longest an action waits for its result before `{"pending": true}`; the
/// watch then asks again with `device_act_status`.
pub const ACT_LIMIT: Duration = Duration::from_secs(8);
/// How long a watch's attach of a focus stays open after the watch last asked
/// for it. The satellite takes an Allow only for a card a **live** attach of the
/// device holds (`card_offered_since`), from the moment that attach was first
/// offered it; so the attach a watch read its card from must still be open when
/// its signed answer arrives (a signature is good for 60 s). Each attach of the
/// same focus within the lease reads the open attach and extends it; it never
/// re-attaches (which would move "offered since" past an answer already signed).
pub const ATTACH_LEASE: Duration = Duration::from_secs(120);
/// The most attaches one watch holds open at once; a new focus past it closes
/// the one the watch asked for longest ago.
pub const MAX_LEASES_PER_WATCH: usize = 4;
/// Pairing starts one source address may make in a minute.
pub const TV_PAIR_START_PER_MINUTE: usize = 20;
/// Pairing polls one source address may make in a minute: a TV polls about
/// once a second, and up to three requests are open at once.
pub const TV_PAIR_POLL_PER_MINUTE: usize = 240;
/// Authenticated requests one Apple TV may make in a minute.
pub const TV_REQUESTS_PER_MINUTE: usize = 90;
/// The longest host name and focus tag an attach names, in bytes.
const MAX_NAME_BYTES: usize = 255;

/// The path prefixes routed as HTTP (an `Upgrade` still goes to the WebSocket):
/// the watch's, the voice summary's and the Apple TV's.
const HTTP_PREFIXES: [&str; 3] = ["/v1/watch/", "/v1/voice/", "/v1/tv/"];
const PATH_PAIR: &str = "/v1/watch/pair";
const PATH_SNAPSHOT: &str = "/v1/watch/snapshot";
const PATH_ATTACH: &str = "/v1/watch/attach";
const PATH_ACT: &str = "/v1/watch/act";
const PATH_VOICE_SUMMARY: &str = "/v1/voice/summary";
const PATH_TV_PAIR_START: &str = "/v1/tv/pair/start";
const PATH_TV_PAIR_POLL: &str = "/v1/tv/pair/poll";
const PATH_TV_UNPAIR: &str = "/v1/tv/unpair";
const PATH_TV_WALL: &str = "/v1/tv/wall";

/// The frame types an attach keeps: what a phone's routed attach with
/// `approval_cards` is sent about the focus's held requests and questions, and
/// how the attach was refused, and nothing else.
///
/// * `session_device_gate`: whether the focus takes device answers
///   (`approvals`);
/// * `session_approval_card`: every card the satellite offers this watch (its
///   `deny_only` judged for a watch);
/// * `session_approval_stall`: each held request's waiting or ended state;
/// * `session_question_state`: where each of the focus's questions stands (the
///   pending single-choice question the watch can answer);
/// * `session_attach_refused`, `host_unavailable`: why there is nothing (tag,
///   host and a closed reason only).
///
/// Never a transcript turn, tool output, pane content or anything else the
/// attach carries.
pub const WATCH_ATTACH_FRAMES: &[&str] = &[
    "session_device_gate",
    "session_approval_card",
    "session_approval_stall",
    "session_question_state",
    "session_attach_refused",
    "host_unavailable",
];

/// The Act verbs a watch may send (`type` of the body): confirm a grant, ask
/// where actions stand, answer a card, answer a question. Never a message, a
/// Stop, a picture or a watch pairing.
pub const WATCH_ACT_VERBS: &[&str] = &[
    "device_act_confirm",
    "device_act_status",
    "device_act_approve",
    "device_act_answer",
];

/// The frame types an action's answer keeps.
const WATCH_ACT_FRAMES: &[&str] = &["device_act_state", "device_act_result", "error"];

/// The frame types (`ServerMsg` `type`) a watch snapshot keeps; every other
/// frame the paired session writes is dropped before the response.
///
/// What the Kit store needs to compute the phone's "Needs you" count and Queue
/// badge (`MergedQueue.rows`, `TabBadges.queue`, `QueueStateGroups`) and the
/// Mac list (`HostScope`, `HostRoster`), and nothing else:
///
/// * `mother_jobs`: jobs of the primary and, with `host`, of each satellite;
/// * `session_list_resp`, `focus_list_resp`, `focus_registry_updated`: sessions
///   and focuses (the rows' text and the focus labels an approval row uses);
/// * `approval_pending`: held tool-permission requests as a count per focus;
/// * `decision_request`, `decision_resolved`: only a satellite's (they carry a
///   `host`): a held decision is a row ("Answer it on your Mac"). The primary's
///   own are not rows and are dropped;
/// * `hosts`: the connected Macs and their egress, for the host list and the
///   work-host rule;
/// * `device_act_state`, `device_act_offer`: the watch's own Act grant, and the
///   open raise it may confirm (what a phone is told right after `Welcome`).
///
/// Never transcripts, pane content, layouts, Fred, Teri, mail, calendar, Perri
/// or PR text, approval cards, or anything targeted at a device.
pub const WATCH_SNAPSHOT_FRAMES: &[&str] = &[
    "mother_jobs",
    "session_list_resp",
    "focus_list_resp",
    "focus_registry_updated",
    "approval_pending",
    "decision_request",
    "decision_resolved",
    "hosts",
    "device_act_state",
    "device_act_offer",
    // "Waiting on you", computed for this watch by the push engine (never taken
    // from the snapshot session, which has no push registration): appended
    // last, exactly once, so the wrist count is the phone's app-icon badge for
    // every item the watch itself may see. Approvals count only once the watch
    // holds Act and the host's last report accepts it, so a read-only watch, or
    // a host that does not accept it, shows fewer than the phone; a host whose
    // uplink is down is not counted; an old phone build with approvals off
    // counts fewer than the watch (forced to approvals on).
    "push_waiting",
];

// ── routing ───────────────────────────────────────────────────────────────────

/// Where a freshly accepted connection goes.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// The WebSocket handshake, exactly as before.
    Ws,
    /// A watch HTTP request.
    Http,
}

#[derive(Debug, PartialEq, Eq)]
enum Class {
    Ws,
    Undecided,
    WatchPath,
}

/// Is `prefix` (the start of a request) a request for a `/v1/watch/…` target?
fn classify(prefix: &[u8]) -> Class {
    // The method: a short run of upper-case letters, then a space.
    let Some(space) = prefix.iter().position(|b| *b == b' ') else {
        return if prefix.len() < 16 && prefix.iter().all(u8::is_ascii_uppercase) {
            Class::Undecided
        } else {
            Class::Ws
        };
    };
    if space == 0 || space > 15 || !prefix[..space].iter().all(u8::is_ascii_uppercase) {
        return Class::Ws;
    }
    let rest = &prefix[space + 1..];
    let mut undecided = false;
    for want in HTTP_PREFIXES {
        let want = want.as_bytes();
        let n = rest.len().min(want.len());
        if rest[..n] == want[..n] {
            if rest.len() >= want.len() {
                return Class::WatchPath;
            }
            undecided = true;
        }
    }
    if undecided {
        Class::Undecided
    } else {
        Class::Ws
    }
}

/// The index just past the blank line that ends a head, if `bytes` has one.
pub(super) fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

/// Does a request head name an `Upgrade` header?
fn has_upgrade(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head);
    text.split("\r\n").skip(1).any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("upgrade"))
    })
}

/// Peek at the head of an accepted connection (nothing is consumed) and decide
/// where it goes. A request that is not for `/v1/watch/…`, or that asks for an
/// upgrade, is the WebSocket handshake's, untouched. Only a request for a watch
/// path waits for its whole head; every other connection is decided on its first
/// bytes. The caller bounds the wait.
pub(super) async fn route(stream: &TcpStream) -> std::io::Result<Route> {
    let mut buf = vec![0u8; MAX_HEAD_BYTES + 1];
    loop {
        let n = stream.peek(&mut buf).await?;
        if n == 0 {
            return Ok(Route::Ws);
        }
        if let Some(route) = decide(&buf[..n]) {
            return Ok(route);
        }
        // Nothing more to decide on yet: wait for more bytes (the caller's
        // deadline ends a client that never sends them).
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// [`route`] for a stream that cannot be peeked (a TLS connection's decrypted
/// bytes): the head is **read** until the same decision can be made, and
/// returned for the caller to give back first (`tls::Rewind`). At most
/// [`MAX_HEAD_BYTES`] + 1 bytes are read. The caller bounds the wait.
pub(super) async fn route_buffered<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> std::io::Result<(Route, Vec<u8>)> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(route) = decide(&buf) {
            return Ok((route, buf));
        }
        let room = (MAX_HEAD_BYTES + 1)
            .saturating_sub(buf.len())
            .min(chunk.len());
        if room == 0 {
            return Ok((Route::Http, buf));
        }
        let n = stream.read(&mut chunk[..room]).await?;
        if n == 0 {
            return Ok((Route::Ws, buf));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Where the start of a request `buf` goes, once that can be told.
fn decide(buf: &[u8]) -> Option<Route> {
    if buf.is_empty() {
        return None;
    }
    match classify(buf) {
        Class::Ws => Some(Route::Ws),
        Class::Undecided => None,
        Class::WatchPath => match head_end(buf) {
            Some(end) if end <= MAX_HEAD_BYTES => Some(if has_upgrade(&buf[..end]) {
                Route::Ws
            } else {
                Route::Http
            }),
            // Too big, or not ended yet inside the limit.
            _ if buf.len() > MAX_HEAD_BYTES => Some(Route::Http),
            _ => None,
        },
    }
}

// ── limits ────────────────────────────────────────────────────────────────────

/// Which of a watch's two rate budgets a request is counted against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Budget {
    /// A snapshot or an attach: [`REQUESTS_PER_MINUTE`].
    Read,
    /// An action: [`ACT_REQUESTS_PER_MINUTE`].
    Act,
    /// A voice summary: [`VOICE_REQUESTS_PER_MINUTE`].
    Voice,
    /// An Apple TV asking to pair, counted per source address.
    TvPairStart,
    /// An Apple TV polling a pairing, counted per source address.
    TvPairPoll,
    /// An authenticated Apple TV request: [`TV_REQUESTS_PER_MINUTE`].
    Tv,
}

impl Budget {
    fn per_minute(self) -> usize {
        match self {
            Self::Read => REQUESTS_PER_MINUTE,
            Self::Act => ACT_REQUESTS_PER_MINUTE,
            Self::Voice => VOICE_REQUESTS_PER_MINUTE,
            Self::TvPairStart => TV_PAIR_START_PER_MINUTE,
            Self::TvPairPoll => TV_PAIR_POLL_PER_MINUTE,
            Self::Tv => TV_REQUESTS_PER_MINUTE,
        }
    }
}

/// What the watch HTTP path keeps between requests: each watch's recent
/// requests, per budget, for its rate limits.
pub struct WatchHttp {
    hits: Mutex<HashMap<(String, Budget), VecDeque<Instant>>>,
    snapshot_limit: Duration,
    voice_limit: Duration,
    snapshot_buffer: usize,
    attach_limit: Duration,
    act_limit: Duration,
    attach_lease: Duration,
    /// The attaches watches hold open, by (device id, host, tag).
    leases: Mutex<HashMap<LeaseKey, Lease>>,
    /// The wall each Apple TV was last built, for [`TV_WALL_CACHE`].
    tv_walls: Mutex<TvWallCache>,
    /// How long a reply may take to write: a peer that never reads cannot hold
    /// the connection open.
    write_timeout: Duration,
}

impl Default for WatchHttp {
    fn default() -> Self {
        Self::new(&super::ws::WsLimits::default())
    }
}

impl WatchHttp {
    pub(super) fn new(limits: &super::ws::WsLimits) -> Self {
        Self {
            hits: Mutex::default(),
            snapshot_limit: limits.watch_snapshot_limit,
            voice_limit: limits.voice_summary_limit,
            snapshot_buffer: limits.watch_snapshot_buffer,
            attach_limit: limits.watch_attach_limit,
            act_limit: limits.watch_act_limit,
            attach_lease: limits.watch_attach_lease,
            leases: Mutex::default(),
            tv_walls: Mutex::default(),
            write_timeout: limits.handshake_timeout,
        }
    }

    /// Count a request of `device_id` against `budget`; `Err(seconds)` is how
    /// long until it may make another once it is over that budget's limit.
    pub fn allow(&self, device_id: &str, budget: Budget, now: Instant) -> Result<(), u64> {
        let mut hits = self.hits.lock().unwrap();
        hits.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = hits.entry((device_id.to_string(), budget)).or_default();
        if q.len() >= budget.per_minute() {
            let oldest = q.front().copied().unwrap_or(now);
            let wait = WINDOW.saturating_sub(now.duration_since(oldest));
            return Err(wait.as_secs().max(1) + u64::from(wait.subsec_nanos() > 0));
        }
        q.push_back(now);
        Ok(())
    }
}

// ── request parsing ───────────────────────────────────────────────────────────

/// A request head, parsed.
#[derive(Debug)]
struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn one<'a>(&'a self, name: &'a str) -> Result<Option<&'a str>, Reply> {
        let mut it = self.all(name);
        let first = it.next();
        if it.next().is_some() {
            return Err(Reply::error(400, "malformed"));
        }
        Ok(first)
    }
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Parse a head (up to and including the blank line). Strict: ASCII only, CRLF
/// line ends only, no continuation lines, HTTP/1.x.
fn parse_head(head: &[u8]) -> Result<Head, Reply> {
    let bad = || Reply::error(400, "malformed");
    if !head.is_ascii() {
        return Err(bad());
    }
    let text = std::str::from_utf8(head).map_err(|_| bad())?;
    let text = text.strip_suffix("\r\n\r\n").ok_or_else(bad)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or_else(bad)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    if !is_token(method) || target.is_empty() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(bad());
    }
    let mut headers = Vec::new();
    for line in lines {
        // No bare CR or LF inside a line, and no obsolete continuation lines.
        if line.contains(['\r', '\n', '\0']) || line.starts_with([' ', '\t']) {
            return Err(bad());
        }
        let (name, value) = line.split_once(':').ok_or_else(bad)?;
        if !is_token(name) {
            return Err(bad());
        }
        headers.push((name.to_string(), value.trim().to_string()));
    }
    Ok(Head {
        method: method.to_string(),
        target: target.to_string(),
        headers,
    })
}

/// The bearer token of a head, if it names one.
fn bearer(head: &Head) -> Result<Option<&str>, Reply> {
    Ok(head.one("authorization")?.and_then(|v| {
        let (scheme, token) = v.split_once(' ')?;
        scheme
            .eq_ignore_ascii_case("bearer")
            .then_some(token.trim())
            .filter(|t| !t.is_empty())
    }))
}

// ── responses ─────────────────────────────────────────────────────────────────

/// A response to write: a status and a JSON body.
pub(super) struct Reply {
    status: u16,
    body: Value,
    retry_after: Option<u64>,
    /// The Apple TV record this reply carries the only copy of the token of:
    /// revoked when the reply could not be written.
    revoke_if_unsent: Option<String>,
}

impl Reply {
    pub(super) fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            retry_after: None,
            revoke_if_unsent: None,
        }
    }

    pub(super) fn error(status: u16, error: &str) -> Self {
        Self {
            status,
            body: json!({ "error": error }),
            retry_after: None,
            revoke_if_unsent: None,
        }
    }

    pub(super) fn too_many(retry_after: u64) -> Self {
        Self {
            status: 429,
            body: json!({ "error": "rate_limited" }),
            retry_after: Some(retry_after),
            revoke_if_unsent: None,
        }
    }

    /// Mark the reply as the only copy of `device_id`'s token.
    pub(super) fn revoke_if_unsent(mut self, device_id: &str) -> Self {
        self.revoke_if_unsent = Some(device_id.to_string());
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            410 => "Gone",
            411 => "Length Required",
            413 => "Payload Too Large",
            415 => "Unsupported Media Type",
            429 => "Too Many Requests",
            503 => "Service Unavailable",
            431 => "Request Header Fields Too Large",
            _ => "Error",
        };
        let body = serde_json::to_vec(&self.body).unwrap_or_default();
        let mut head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            body.len()
        );
        if let Some(secs) = self.retry_after {
            head.push_str(&format!("Retry-After: {secs}\r\n"));
        }
        if self.status == 405 {
            head.push_str("Allow: POST\r\n");
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&body);
        out
    }
}

/// Write `reply` and close, within `limit`: a peer that never reads is cut.
/// `true` when the whole reply was written and flushed.
async fn write_reply<W: AsyncWriteExt + Unpin>(
    stream: &mut W,
    reply: &Reply,
    limit: Duration,
) -> bool {
    tokio::time::timeout(limit, async {
        let sent = stream.write_all(&reply.bytes()).await.is_ok() && stream.flush().await.is_ok();
        let _ = stream.shutdown().await;
        sent
    })
    .await
    .unwrap_or(false)
}

// ── serving ───────────────────────────────────────────────────────────────────

/// Read a request head off the socket (consuming it). `Ok(None)`: the peer
/// closed. `Err(reply)`: it is too big. Bytes read past the blank line are the
/// start of the body and are returned.
async fn read_head(
    stream: &mut ListenerIo,
    deadline: TokioInstant,
) -> Result<Option<(Vec<u8>, Vec<u8>)>, Reply> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = head_end(&buf) {
            if end > MAX_HEAD_BYTES {
                return Err(Reply::error(431, "head_too_large"));
            }
            let rest = buf.split_off(end);
            return Ok(Some((buf, rest)));
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(Reply::error(431, "head_too_large"));
        }
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return Ok(None),
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Serve one watch HTTP request on a connection `ws::serve` routed here.
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_http(
    mut stream: ListenerIo,
    ip: IpAddr,
    slot: UnauthSlot,
    hub: Arc<DeviceHub>,
    shared: Arc<WsShared>,
    limiter: Arc<UpgradeLimiter>,
    watch: Arc<WatchHttp>,
    deadline: TokioInstant,
) -> Result<()> {
    let (head, leftover) = match read_head(&mut stream, deadline).await {
        Ok(Some(parts)) => parts,
        // Silent, slow or gone: cut, with no answer.
        Ok(None) => return Ok(()),
        Err(reply) => {
            write_reply(&mut stream, &reply, watch.write_timeout).await;
            return Ok(());
        }
    };
    let reply = handle(
        &mut stream,
        &head,
        leftover,
        ip,
        slot,
        &hub,
        &shared,
        &limiter,
        &watch,
        deadline,
    )
    .await;
    let Some(reply) = reply else { return Ok(()) };
    let sent = write_reply(&mut stream, &reply, watch.write_timeout).await;
    if let (false, Some(device_id)) = (sent, &reply.revoke_if_unsent) {
        hub.revoke_uncollected_tv(device_id);
    }
    Ok(())
}

/// Everything after the head is read; `None` cuts the connection unanswered.
#[allow(clippy::too_many_arguments)]
async fn handle(
    stream: &mut ListenerIo,
    head: &[u8],
    leftover: Vec<u8>,
    ip: IpAddr,
    slot: UnauthSlot,
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    limiter: &UpgradeLimiter,
    watch: &WatchHttp,
    deadline: TokioInstant,
) -> Option<Reply> {
    let head = match parse_head(head) {
        Ok(h) => h,
        Err(reply) => return Some(reply),
    };
    // Browsers always send `Origin`; native apps never do: the same rule as the
    // WebSocket upgrade.
    if head.all("origin").next().is_some() {
        return Some(Reply::error(403, "origin"));
    }
    if !matches!(
        head.target.as_str(),
        PATH_PAIR
            | PATH_SNAPSHOT
            | PATH_ATTACH
            | PATH_ACT
            | PATH_VOICE_SUMMARY
            | PATH_TV_PAIR_START
            | PATH_TV_PAIR_POLL
            | PATH_TV_UNPAIR
            | PATH_TV_WALL
    ) {
        return Some(Reply::error(404, "not_found"));
    }
    if head.method != "POST" {
        return Some(Reply::error(405, "method_not_allowed"));
    }
    let length = match content_length(&head) {
        Ok(n) => n,
        Err(reply) => return Some(reply),
    };
    let json_type = head.one("content-type").ok().flatten().is_some_and(|v| {
        v.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    });
    if !json_type {
        return Some(Reply::error(415, "unsupported_media_type"));
    }

    if head.target == PATH_PAIR {
        // No token: counted against the unauthenticated limits like an upgrade.
        if !limiter.allow(ip, Instant::now()) {
            return Some(Reply::too_many(60));
        }
        let body = match read_body(stream, leftover, length, deadline).await {
            Some(b) => b,
            None => return None,
        };
        let reply = pair(hub, &body, stream.is_secure());
        drop(slot);
        return Some(reply);
    }

    if matches!(head.target.as_str(), PATH_TV_PAIR_START | PATH_TV_PAIR_POLL) {
        // No token: counted per source address (a TV polls about once a second).
        let budget = if head.target == PATH_TV_PAIR_START {
            Budget::TvPairStart
        } else {
            Budget::TvPairPoll
        };
        if let Err(secs) = watch.allow(&ip.to_string(), budget, Instant::now()) {
            return Some(Reply::too_many(secs));
        }
        let body = read_body(stream, leftover, length, deadline).await?;
        let reply = if head.target == PATH_TV_PAIR_START {
            super::tv_http::pair_start(hub, &body)
        } else {
            super::tv_http::pair_poll(hub, &body, stream.is_secure())
        };
        drop(slot);
        return Some(reply);
    }

    // Everything else: a device's token. An address already over the unauthenticated
    // limit is refused before the token is looked at, so a guesser at the limit
    // cannot tell a right token from a wrong one.
    if limiter.over_limit(ip, Instant::now()) {
        return Some(Reply::too_many(60));
    }
    let token = match bearer(&head) {
        Ok(t) => t,
        Err(reply) => return Some(reply),
    };
    let id = match token.map(|t| hub.present_token(t, stream.is_secure(), Some(ip))) {
        Some(TokenCheck::Active { id }) => id,
        other => {
            // Unknown (or no) token, or a revoked one: counted like an
            // unauthenticated upgrade, so a guesser is limited per address.
            if !limiter.allow(ip, Instant::now()) {
                return Some(Reply::too_many(60));
            }
            let why = if matches!(other, Some(TokenCheck::Revoked)) {
                "revoked"
            } else {
                "unknown"
            };
            return Some(Reply::error(401, why));
        }
    };
    let kind = hub.registry().kind_of(&id);
    if matches!(head.target.as_str(), PATH_TV_UNPAIR | PATH_TV_WALL) {
        // The Apple TV paths are for Apple TVs only.
        if kind.map(|k| k.rules().transport) != Some(KindTransport::TvHttp) {
            return Some(Reply::error(403, "not_a_tv"));
        }
    } else if head.target == PATH_VOICE_SUMMARY {
        // The voice summary is for a phone or an iPad only.
        if !kind.is_some_and(|k| k.is_phone_or_ipad()) {
            return Some(Reply::error(403, "not_a_phone"));
        }
    } else if kind.map(|k| k.rules().transport) != Some(KindTransport::WatchHttp) {
        // The watch paths are for watches only.
        return Some(Reply::error(403, "not_a_watch"));
    }
    // Authenticated: no longer counted against the unauthenticated caps. An
    // action has its own budget: reads can never use up the watch's answer.
    drop(slot);
    // How it reached us, written with `last_seen_at`.
    hub.registry()
        .note_transport(&id, super::devices::LastTransport::of(stream.is_secure()));
    hub.registry().touch(&id);
    let budget = match head.target.as_str() {
        PATH_ACT => Budget::Act,
        PATH_VOICE_SUMMARY => Budget::Voice,
        PATH_TV_UNPAIR | PATH_TV_WALL => Budget::Tv,
        _ => Budget::Read,
    };
    if let Err(secs) = watch.allow(&id, budget, Instant::now()) {
        return Some(Reply::too_many(secs));
    }
    let body = read_body(stream, leftover, length, deadline).await?;
    let body = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => return Some(Reply::error(400, "malformed")),
    };
    // A revoke between the check at the door and now: the same refusal.
    if !matches!(
        hub.registry().standing(&id),
        Some(super::devices::DeviceStanding::Active)
    ) {
        return Some(Reply::error(401, "revoked"));
    }
    Some(match head.target.as_str() {
        PATH_ATTACH => attach(hub, shared, watch, &id, &body).await,
        PATH_ACT => act(hub, shared, watch, &id, body).await,
        PATH_VOICE_SUMMARY => voice_summary(hub, shared, watch, &id, &body).await,
        PATH_TV_UNPAIR => super::tv_http::unpair(hub, &id),
        PATH_TV_WALL => tv_wall(hub, shared, watch, &id, &body).await,
        _ => snapshot(hub, shared, watch, &id).await,
    })
}

/// The body's length: required, exactly one, at most [`MAX_BODY_BYTES`], and no
/// `Transfer-Encoding` at all (a chunked body is never read).
fn content_length(head: &Head) -> Result<usize, Reply> {
    if head.all("transfer-encoding").next().is_some() {
        return Err(Reply::error(400, "transfer_encoding"));
    }
    let Some(value) = head.one("content-length")? else {
        return Err(Reply::error(411, "length_required"));
    };
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) || value.len() > 9 {
        return Err(Reply::error(400, "malformed"));
    }
    let n: usize = value.parse().map_err(|_| Reply::error(400, "malformed"))?;
    if n > MAX_BODY_BYTES {
        return Err(Reply::error(413, "body_too_large"));
    }
    Ok(n)
}

/// The `length` body bytes, `leftover` first. `None`: the peer went quiet or
/// away before sending them (cut).
async fn read_body(
    stream: &mut ListenerIo,
    leftover: Vec<u8>,
    length: usize,
    deadline: TokioInstant,
) -> Option<Vec<u8>> {
    let mut body = leftover;
    body.truncate(length);
    while body.len() < length {
        let mut chunk = vec![0u8; (length - body.len()).min(8192)];
        match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => body.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
    Some(body)
}

// ── pair ──────────────────────────────────────────────────────────────────────

/// `POST /v1/watch/pair`: `{"code", "name"}`. The kind is forced to `watch`;
/// any `kind` in the body is ignored.
fn pair(hub: &DeviceHub, body: &[u8], secure: bool) -> Reply {
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return Reply::error(400, "malformed"),
    };
    // `name` is read for shape only: the daemon names every watch itself.
    let (Some(code), Some(name)) = (
        parsed.get("code").and_then(Value::as_str),
        parsed.get("name").and_then(Value::as_str),
    ) else {
        return Reply::error(400, "malformed");
    };
    if code.len() > 64 || name.len() > 256 {
        return Reply::error(400, "malformed");
    }
    match hub.pair_watch_http(code, secure) {
        Ok(paired) => {
            let mut body = json!({
                "device_id": paired.device_id,
                "token": paired.token.0,
                "primary": {
                    "name": primary_name(),
                    "port": hub.ws_port(),
                    "addresses": hub.watch_addresses(),
                },
            });
            // Information only: the watch takes its pin from the phone.
            if let Some(pin) = hub.tls_pin() {
                body["pin"] = json!(pin);
            }
            Reply::ok(body)
        }
        Err(PairRefusedReason::Expired) => Reply::error(410, "expired"),
        Err(PairRefusedReason::Invalid) => Reply::error(400, "invalid"),
    }
}

/// This Mac's name for the watch to show.
pub(super) fn primary_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buf.len()` bytes into `buf`.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return "Mac".to_string();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name: String = String::from_utf8_lossy(&buf[..end])
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = name.trim_end_matches(".local").to_string();
    if name.is_empty() {
        "Mac".to_string()
    } else {
        name
    }
}

// ── attach ────────────────────────────────────────────────────────────────────

/// The `type` of a frame as it is written to a device.
fn type_of(frame: &ServerMsg) -> Option<String> {
    serde_json::to_value(frame)
        .ok()?
        .get("type")?
        .as_str()
        .map(str::to_owned)
}

/// The frames of `collected` a paired device's targeted queue would write,
/// restricted to the types in `keep`.
fn as_written(collected: Vec<ServerMsg>, shared: &WsShared, keep: &[&str]) -> Vec<Value> {
    let sensitive = shared
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .for_devices();
    collected
        .into_iter()
        .filter_map(|m| targeted_outbound(PeerTrust::Paired, m, &sensitive))
        .filter(|m| type_of(m).is_some_and(|t| keep.contains(&t.as_str())))
        .filter_map(|m| serde_json::to_value(m).ok())
        .collect()
}

/// `(device id, host, tag)`: one open attach per watch and focus.
type LeaseKey = (String, String, String);

/// What a watch's open attach has told it so far: the latest frame of each
/// card, stall, question and the gate (keyed as the satellite keys them), in
/// the order each first arrived. Transcript frames are never kept.
#[derive(Debug, Default)]
struct LeaseView {
    frames: Vec<(String, ServerMsg)>,
    /// How many ends of replay the host has sent (the opening one, then one
    /// per look): a read waits for the next.
    replays: u64,
    /// A refusal arrived: the view is final.
    refused: bool,
    /// The attach is closed: nothing more will arrive.
    ended: bool,
}

impl LeaseView {
    /// A view that is over before it began (a refusal, an unavailable host).
    fn finished(frames: Vec<ServerMsg>) -> Self {
        let mut view = Self::default();
        for m in frames {
            view.fold(m);
        }
        view.refused = true;
        view.ended = true;
        view
    }

    /// Take `m` into the view; `true` when it ends the attach (a refusal).
    fn fold(&mut self, m: ServerMsg) -> bool {
        let (key, ends) = match &m {
            ServerMsg::SessionDeviceGate { approvals, .. } => {
                // Cards are offered only while the gate is open.
                if *approvals != Some(crate::approvals::device::ApprovalsGate::Open) {
                    self.frames.retain(|(k, _)| !k.starts_with("c:"));
                }
                ("gate".to_string(), false)
            }
            ServerMsg::SessionApprovalCard { card, .. } => (format!("c:{}", card.card_id), false),
            ServerMsg::SessionApprovalStall {
                stall_id, state, ..
            } => {
                // A card ends with its stall (the stall id is the card id's
                // first 16 characters).
                if *state != super::protocol::StallState::Waiting {
                    let card = format!("c:{stall_id}");
                    self.frames.retain(|(k, _)| !k.starts_with(&card));
                }
                (format!("s:{stall_id}"), false)
            }
            ServerMsg::SessionQuestionState {
                turn_id,
                block_index,
                ..
            } => (format!("q:{turn_id}:{block_index}"), false),
            ServerMsg::SessionAttachRefused { .. }
            | ServerMsg::HostUnavailable { .. }
            | ServerMsg::Error { .. }
            | ServerMsg::Withheld { .. } => ("end".to_string(), true),
            // A transcript turn, or anything else: never kept.
            _ => return false,
        };
        match self.frames.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = m,
            None => self.frames.push((key, m)),
        }
        if ends {
            self.refused = true;
        }
        ends
    }

    /// Is the read that waits for `replays` ends complete?
    fn complete_for(&self, replays: u64) -> bool {
        self.refused || (replays > 0 && self.replays >= replays)
    }
}

/// A watch's open attach of one focus.
struct Lease {
    view: tokio::sync::watch::Receiver<LeaseView>,
    /// The router's key for it.
    conn_key: String,
    /// Hands the holder the signal of the host's next end of replay.
    looks: mpsc::UnboundedSender<oneshot::Receiver<()>>,
    /// When it closes unless asked for again.
    until: Arc<Mutex<TokioInstant>>,
    /// When it was routed: its first read's ceiling is `opened + ATTACH_LIMIT`.
    opened: TokioInstant,
    last_used: Instant,
    /// Closes it now (another focus pushed it out).
    stop: Option<oneshot::Sender<()>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

/// `POST /v1/watch/attach`: `{"host", "tag"}`. The routed attach a phone's
/// `session_attach {host, tag, approval_cards: true}` is given, under this
/// watch's own device id (so the satellite decides its cards for this device
/// and its kind, and the primary delivers a card only by its own Act checks).
/// Only [`WATCH_ATTACH_FRAMES`] are answered.
///
/// The first attach of a focus waits for the host's end-of-replay marker (an
/// uplink envelope after the attach's snapshot and first Act frames, never a
/// frame, see `UplinkFrame::ReplayEnd`): every reply ahead of it is then in
/// hand, so completion is deterministic. [`ATTACH_LIMIT`] is a ceiling only:
/// what arrived, with `complete: false`. The attach then stays open for
/// [`ATTACH_LEASE`] after the watch last asked for it (see there), and a later
/// attach of the same focus answers what the open attach says now.
async fn attach(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    body: &Value,
) -> Reply {
    let field = |name: &str| {
        body.get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= MAX_NAME_BYTES)
    };
    let (Some(host), Some(tag)) = (field("host"), field("tag")) else {
        return Reply::error(400, "malformed");
    };
    hub.registry().touch(device_id);
    // A phone lists a host's focuses before it attaches one, which is how the
    // router learns what that host publishes (it routes an attach only for a
    // published tag). A watch cannot, so its attach does it first when needed.
    if !hub.router().publishes(host, tag) {
        learn_published(hub, device_id, host, watch.attach_limit).await;
    }
    let LeaseRead {
        mut view,
        replays,
        conn_key,
        wait_until,
    } = lease_for(hub, shared, watch, device_id, host, tag);
    // `Err`: the ceiling. A closed attach is answered as it stands.
    let _ = tokio::time::timeout_at(
        wait_until,
        view.wait_for(|v| v.complete_for(replays) || v.ended),
    )
    .await;
    let (mut frames, complete, heard_end) = {
        let v = view.borrow();
        let frames: Vec<ServerMsg> = v.frames.iter().map(|(_, m)| m.clone()).collect();
        (frames, v.complete_for(replays), v.replays > 0)
    };
    // A card, and a gate that carries `approvals`, only while the router would
    // deliver one now: the watch holds Act and the host's last report accepts
    // it (a frame it no longer delivers cannot take an old one back).
    let may_be_shown =
        hub.registry().act_key(device_id).is_some() && hub.host_accepts(host, device_id);
    // Cards only from a host that has sent an end of replay on this attach:
    // only a daemon that knows the wrist rule sends one.
    let cards_from_host = may_be_shown && heard_end;
    frames.retain(|m| match m {
        ServerMsg::SessionApprovalCard { .. } => cards_from_host,
        ServerMsg::SessionDeviceGate {
            approvals: Some(_), ..
        } => may_be_shown,
        _ => true,
    });
    let offered = hold_to_the_wrist(&mut frames);
    let frames = as_written(frames, shared, WATCH_ATTACH_FRAMES);
    if let Some(conn_key) = conn_key {
        let served: Vec<(String, String)> = offered
            .into_iter()
            .filter(|(id, _)| {
                frames.iter().any(|f| {
                    f["type"] == "session_approval_card" && f["card"]["card_id"] == id.as_str()
                })
            })
            .collect();
        hub.note_wrist_passes(&conn_key, device_id, host, served);
        // The lease ended while this read was answered: what it noted goes too
        // (the holder marks the view ended before it forgets).
        if view.borrow().ended {
            hub.forget_wrist_passes(&conn_key);
        }
    }
    // Counts only: never a frame's content.
    info!(device = %device_id, frames = frames.len(), complete, "watch attach served");
    Reply::ok(json!({
        "v": 1,
        "as_of_ms": chrono::Utc::now().timestamp_millis().max(0),
        "complete": complete,
        "frames": frames,
    }))
}

/// Hold every card in `frames` to the wrist on this primary, with the same rule
/// the host ran ([`card_fits_a_wrist`]): a card that offers Allow but does not
/// fit is given as Deny-only, `wrist_limit` (`deny_only` is outside the
/// digest, so no signed field changes). A host on an older daemon applies a
/// phone's limits; this is what keeps the wrist limit whatever it runs. The
/// `(card id, digest)` of every card left Allow-able: what this watch may
/// Allow (see `DeviceHub::wrist_passed`).
fn hold_to_the_wrist(frames: &mut [ServerMsg]) -> Vec<(String, String)> {
    let mut allowable = Vec::new();
    for m in frames.iter_mut() {
        let ServerMsg::SessionApprovalCard { card, .. } = m else {
            continue;
        };
        if card_fits_a_wrist(card) {
            allowable.push((card.card_id.clone(), card.card_digest.clone()));
        } else if card.deny_only.is_none() {
            card.deny_only = Some(DenyOnly::WristLimit);
        }
    }
    allowable
}

/// Route a focus list to `host` as the watch's own read and wait for its
/// answer (at most `limit`): the router takes the host's published tags from
/// it. The list itself is never answered to the watch.
async fn learn_published(hub: &Arc<DeviceHub>, device_id: &str, host: &str, limit: Duration) {
    let conn_key = format!("watch-list:{}", uuid::Uuid::new_v4());
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
    let routed = hub.router().route_for_device(
        host,
        ClientMsg::FocusList {
            host: Some(host.to_string()),
        },
        &tx,
        &conn_key,
        std::time::Instant::now(),
        Some(device_id),
    );
    drop(tx);
    if routed == Routed::Sent {
        let _ = tokio::time::timeout(limit, rx.recv()).await;
    }
    hub.router().drop_requester(&conn_key);
}

/// What one attach read waits on.
struct LeaseRead {
    view: tokio::sync::watch::Receiver<LeaseView>,
    /// How many ends of replay the read waits for (0: none will come).
    replays: u64,
    /// The open attach's router key (`None`: a view that is already over).
    conn_key: Option<String>,
    /// The latest the read waits.
    wait_until: TokioInstant,
}

/// The view of this watch's open attach of `host`/`tag`, extended and asked
/// to look again; or a new attach, routed now.
///
/// The wait: a new attach, or a look at a host that has sent an end of replay,
/// waits up to [`ATTACH_LIMIT`] for the next one. A host that has sent none by
/// the first read's ceiling (an older daemon) is taken, for the rest of the
/// lease, as one that never will: a later read waits no longer than that
/// first ceiling (`opened + ATTACH_LIMIT`), so it answers at once, `complete:
/// false` and with no cards. If such a host sends one later after all, the
/// lease is read as any other from then on.
fn lease_for(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    host: &str,
    tag: &str,
) -> LeaseRead {
    let key: LeaseKey = (device_id.to_string(), host.to_string(), tag.to_string());
    let now = TokioInstant::now();
    let until = now + watch.attach_lease;
    let closed = |view| LeaseRead {
        view,
        replays: 0,
        conn_key: None,
        wait_until: now + watch.attach_limit,
    };
    let mut leases = watch.leases.lock().unwrap();
    leases.retain(|_, l| !l.view.borrow().ended);
    if let Some(lease) = leases.get_mut(&key) {
        *lease.until.lock().unwrap() = until;
        lease.last_used = Instant::now();
        let read = |replays, wait_until| LeaseRead {
            view: lease.view.clone(),
            replays,
            conn_key: Some(lease.conn_key.clone()),
            wait_until,
        };
        // A host that never sent an end of replay (an older one) is not asked
        // for another, and the read waits no longer than the first one did.
        let seen = lease.view.borrow().replays;
        if seen == 0 {
            return read(0, lease.opened + watch.attach_limit);
        }
        let (end_tx, end_rx) = oneshot::channel::<()>();
        if hub.router().look_again(&lease.conn_key, end_tx) && lease.looks.send(end_rx).is_ok() {
            return read(seen + 1, now + watch.attach_limit);
        }
        return read(seen, now + watch.attach_limit);
    }
    let msg = ClientMsg::SessionAttach {
        tag: tag.to_string(),
        host: Some(host.to_string()),
        approval_cards: true,
    };
    // The requesting peer's own refusal rules, as a phone's attach runs them.
    let sensitive = shared
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .for_devices();
    if refuse_for_network(&msg, &sensitive) {
        let refusal = ServerMsg::SessionAttachRefused {
            tag: tag.to_string(),
            host: Some(host.to_string()),
            reason: AttachRefusal::StaysOnHost,
            kept: None,
        };
        return closed(closed_view(vec![refusal]));
    }
    let conn_key = format!("watch-attach:{}", uuid::Uuid::new_v4());
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
    let (end_tx, end_rx) = oneshot::channel::<()>();
    let routed = hub.router().route_watch_attach(
        host,
        msg,
        &tx,
        &conn_key,
        std::time::Instant::now(),
        device_id,
        end_tx,
    );
    // Only the router's copy keeps the attach's channel open.
    drop(tx);
    let refused = match routed {
        Routed::Sent => None,
        Routed::Unavailable(reason) => Some(vec![ServerMsg::HostUnavailable {
            host: host.to_string(),
            reason,
        }]),
        // The router sent its refusal to the channel.
        Routed::Refused | Routed::NotRoutable => {
            hub.router().drop_requester(&conn_key);
            let mut frames = Vec::new();
            while let Ok(m) = rx.try_recv() {
                frames.push(m);
            }
            Some(frames)
        }
    };
    if let Some(frames) = refused {
        return closed(closed_view(frames));
    }
    // Room for it: the watch's least recently asked attach is closed first.
    let mine = || leases.iter().filter(|(k, _)| k.0 == device_id);
    if mine().count() >= MAX_LEASES_PER_WATCH {
        let oldest = mine()
            .min_by_key(|(_, l)| l.last_used)
            .map(|(k, _)| k.clone());
        if let Some(oldest) = oldest {
            leases.remove(&oldest);
        }
    }
    let (view_tx, view_rx) = tokio::sync::watch::channel(LeaseView::default());
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (looks_tx, looks_rx) = mpsc::unbounded_channel::<oneshot::Receiver<()>>();
    let until = Arc::new(Mutex::new(until));
    tokio::spawn(hold_attach(
        Arc::clone(hub),
        conn_key.clone(),
        AttachFeeds {
            frames: rx,
            end: end_rx,
            looks: looks_rx,
            stop: stop_rx,
        },
        view_tx,
        Arc::clone(&until),
    ));
    leases.insert(
        key,
        Lease {
            view: view_rx.clone(),
            conn_key: conn_key.clone(),
            looks: looks_tx,
            until,
            opened: now,
            last_used: Instant::now(),
            stop: Some(stop_tx),
        },
    );
    LeaseRead {
        view: view_rx,
        replays: 1,
        conn_key: Some(conn_key),
        wait_until: now + watch.attach_limit,
    }
}

/// A view that is over before it began.
fn closed_view(frames: Vec<ServerMsg>) -> tokio::sync::watch::Receiver<LeaseView> {
    tokio::sync::watch::channel(LeaseView::finished(frames)).1
}

/// What a held attach listens to.
struct AttachFeeds {
    /// The routed attach's replies.
    frames: mpsc::UnboundedReceiver<ServerMsg>,
    /// The host's opening end of replay.
    end: oneshot::Receiver<()>,
    /// The signal of each later end of replay (one per look).
    looks: mpsc::UnboundedReceiver<oneshot::Receiver<()>>,
    /// Close now.
    stop: oneshot::Receiver<()>,
}

/// Hold one watch attach open: fold what it is sent into its view until it is
/// refused, its host goes, it is pushed out, or its lease runs out; then detach
/// it on the host. Each end of replay the host sends counts one in the view,
/// after every reply that came ahead of it.
async fn hold_attach(
    hub: Arc<DeviceHub>,
    conn_key: String,
    feeds: AttachFeeds,
    view: tokio::sync::watch::Sender<LeaseView>,
    until: Arc<Mutex<TokioInstant>>,
) {
    let AttachFeeds {
        frames: mut rx,
        end,
        mut looks,
        mut stop,
    } = feeds;
    let mut end = Some(end);
    loop {
        let deadline = *until.lock().unwrap();
        tokio::select! {
            // Every reply ahead of an end marker is taken first.
            biased;
            m = rx.recv() => {
                // `None`: the router forgot the attach (its host went away).
                let Some(m) = m else { break };
                let mut ends = false;
                view.send_modify(|v| ends = v.fold(m));
                if ends {
                    break;
                }
            }
            heard = async {
                match end.as_mut() {
                    Some(e) => e.await,
                    None => std::future::pending().await,
                }
            } => {
                end = None;
                // `Err`: replaced by a later look's signal, or the attach is gone
                // (which the replies' channel closing says).
                if heard.is_ok() {
                    view.send_modify(|v| v.replays += 1);
                }
            }
            Some(next) = looks.recv() => end = Some(next),
            _ = &mut stop => break,
            _ = tokio::time::sleep_until(deadline) => {
                // Asked for again meanwhile: the deadline moved.
                if TokioInstant::now() >= *until.lock().unwrap() {
                    break;
                }
            }
        }
    }
    hub.router().drop_requester(&conn_key);
    // Ended first, then forgotten: a read that noted passes meanwhile sees the
    // end and forgets them itself.
    view.send_modify(|v| v.ended = true);
    hub.forget_wrist_passes(&conn_key);
}

// ── act ───────────────────────────────────────────────────────────────────────

/// What an action's answer waits for.
enum Awaiting {
    /// Nothing: a confirm is decided while it is dispatched.
    Nothing,
    /// A last word (`ActState::is_terminal`) on this action id.
    Final(String),
    /// A word on each of these action ids (a status read).
    Each(Vec<String>),
}

impl Awaiting {
    fn of(msg: &ClientMsg) -> Self {
        match msg {
            ClientMsg::DeviceActApprove { proof, .. }
            | ClientMsg::DeviceActDecide { proof, .. }
            | ClientMsg::DeviceActAnswer { proof, .. } => Self::Final(proof.action_id.clone()),
            ClientMsg::DeviceActStatus { action_ids, .. } => Self::Each(action_ids.clone()),
            _ => Self::Nothing,
        }
    }

    /// Is `frame` addressed to this action?
    fn addressed(&self, frame: &ServerMsg) -> bool {
        match (self, frame) {
            (Self::Nothing, ServerMsg::DeviceActState { .. } | ServerMsg::Error { .. }) => true,
            (Self::Final(id), ServerMsg::DeviceActResult { action_id, .. }) => action_id == id,
            (Self::Each(ids), ServerMsg::DeviceActResult { action_id, .. }) => {
                ids.contains(action_id)
            }
            _ => false,
        }
    }

    /// Keep `frame` in `kept` if it is addressed to this action.
    fn keep(&self, frame: ServerMsg, kept: &mut Vec<ServerMsg>) {
        if self.addressed(&frame) {
            kept.push(frame);
        }
    }

    /// Has everything it waits for arrived in `frames`?
    fn done(&self, frames: &[ServerMsg]) -> bool {
        let result = |id: &str, last: bool| {
            frames.iter().any(|f| {
                matches!(f, ServerMsg::DeviceActResult { action_id, state, .. }
                    if action_id == id && (!last || state.is_terminal()))
            })
        };
        match self {
            Self::Nothing => true,
            Self::Final(id) => result(id, true),
            Self::Each(ids) => ids.iter().all(|id| result(id, false)),
        }
    }
}

/// `POST /v1/watch/act`: exactly one Act verb as the phone sends it, of a type
/// on [`WATCH_ACT_VERBS`] (anything else: 400 `not_allowed`). Dispatched through
/// `DeviceHub::act_dispatch` as this watch's own record (`PeerTrust::Paired`,
/// the device id from the token, never from the body): the same signature,
/// key, expiry, rate, first-answer-wins, audit and Device activity as a
/// WebSocket device's verb, and the same idempotence for the same signed
/// bytes. Answers the frames addressed to it once its last word is in, else
/// at [`ACT_LIMIT`] what arrived with `pending: true`.
async fn act(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    body: Value,
) -> Reply {
    let allowed = body
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| WATCH_ACT_VERBS.contains(&t));
    if !allowed {
        return Reply::error(400, "not_allowed");
    }
    let msg = match serde_json::from_value::<ClientMsg>(body) {
        Ok(
            m @ (ClientMsg::DeviceActConfirm { .. }
            | ClientMsg::DeviceActStatus { .. }
            | ClientMsg::DeviceActApprove { .. }
            | ClientMsg::DeviceActDecide { .. }
            | ClientMsg::DeviceActAnswer { .. }),
        ) => m,
        Ok(_) => return Reply::error(400, "not_allowed"),
        Err(_) => return Reply::error(400, "malformed"),
    };
    hub.registry().touch(device_id);
    let awaiting = Awaiting::of(&msg);
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
    // What is sent to this watch while the request is open reaches it here,
    // as it would reach a phone's connection.
    let listening = hub.attach_quiet_sender(device_id, tx.clone());
    let conn_key = format!("watch-act:{}", uuid::Uuid::new_v4());
    let _ = hub.act_dispatch(&msg, PeerTrust::Paired, Some(device_id), &conn_key, &tx);
    let mut kept: Vec<ServerMsg> = Vec::new();
    let ceiling = tokio::time::sleep(watch.act_limit);
    tokio::pin!(ceiling);
    let pending = loop {
        while let Ok(m) = rx.try_recv() {
            awaiting.keep(m, &mut kept);
        }
        if awaiting.done(&kept) {
            break false;
        }
        tokio::select! {
            Some(m) = rx.recv() => awaiting.keep(m, &mut kept),
            _ = &mut ceiling => break true,
        }
    };
    drop(listening);
    let frames = as_written(kept, shared, WATCH_ACT_FRAMES);
    info!(device = %device_id, frames = frames.len(), pending, "watch action served");
    Reply::ok(json!({
        "v": 1,
        "as_of_ms": chrono::Utc::now().timestamp_millis().max(0),
        "frames": frames,
        "pending": pending,
    }))
}

// ── snapshot ──────────────────────────────────────────────────────────────────

/// Is `frame` one a watch snapshot keeps?
fn keep(frame: &Value) -> bool {
    let Some(kind) = frame.get("type").and_then(Value::as_str) else {
        return false;
    };
    if !WATCH_SNAPSHOT_FRAMES.contains(&kind) {
        return false;
    }
    // A decision is a row only when a satellite holds it.
    if matches!(kind, "decision_request" | "decision_resolved") {
        return frame
            .get("host")
            .and_then(Value::as_str)
            .is_some_and(|h| !h.is_empty());
    }
    true
}

// ── the Apple TV wall ─────────────────────────────────────────────────────────

/// How long a built wall answers the same TV's next polls (the TV asks about
/// once a second; a profile change must still show within two seconds).
const TV_WALL_CACHE: Duration = Duration::from_millis(500);

/// The last wall built per (device id, privacy), and when.
/// The profile version it was built under rides along: a changed profile makes it stale.
type TvWallCache = HashMap<(String, bool), (Instant, u64, Arc<super::tv_wall::TvWall>)>;

/// `POST /v1/tv/wall`: the wall for one Apple TV (`docs/device-tv.md` T5).
/// Read-only. The body is `{"after"?, "privacy"?}` and nothing else is read: the
/// TV's level for any host comes from its own record on the primary, never from
/// the request.
async fn tv_wall(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    body: &Value,
) -> Reply {
    // A TV may only ask for less: anything but an explicit `false` (or an
    // absent or `null` value) is `true`.
    let privacy = !matches!(
        body.get("privacy"),
        None | Some(Value::Null | Value::Bool(false))
    );
    let after = body.get("after").and_then(Value::as_str);
    let key = (device_id.to_string(), privacy);
    let cached = {
        let mut walls = watch.tv_walls.lock().unwrap();
        let version = hub.registry().tv_profile_version();
        walls.retain(|_, (at, built_at, _)| at.elapsed() < TV_WALL_CACHE && *built_at == version);
        walls.get(&key).map(|(_, _, wall)| Arc::clone(wall))
    };
    let wall = match cached {
        Some(wall) => wall,
        None => match build_tv_wall(hub, shared, watch, device_id, privacy).await {
            Ok((wall, version)) => {
                let wall = Arc::new(wall);
                let mut walls = watch.tv_walls.lock().unwrap();
                walls.insert(key, (Instant::now(), version, Arc::clone(&wall)));
                wall
            }
            Err(reply) => return reply,
        },
    };
    // Counts only: never a name, a frame or a body.
    debug!(device = %device_id, hosts = wall.hosts.len(), "tv wall served");
    if after == Some(wall.rev.as_str()) {
        return match serde_json::to_value(super::tv_wall::Unchanged {
            v: wall.v,
            rev: wall.rev.clone(),
            as_of_ms: wall.as_of_ms,
            unchanged: true,
        }) {
            Ok(body) => Reply::ok(body),
            Err(_) => Reply::error(503, "wall_unavailable"),
        };
    }
    match serde_json::to_value(&*wall) {
        Ok(body) => Reply::ok(body),
        Err(_) => Reply::error(503, "wall_unavailable"),
    }
}

/// The repository-name rule from the push engine's config; the strictest
/// (defaults only) when there is no push engine.
fn repo_rule(push: Option<&Arc<crate::push::PushEngine>>) -> super::glance::RepoRule {
    push.map(|p| p.repo_rule()).unwrap_or_default()
}

/// Collect the TV's own view and build its wall from it.
async fn build_tv_wall(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    privacy: bool,
) -> Result<(super::tv_wall::TvWall, u64), Reply> {
    let Some(tv) = hub.registry().tv_wall_key(device_id) else {
        return Err(Reply::error(401, "revoked"));
    };
    let view = collect_device_view(
        hub,
        shared,
        device_id,
        watch.snapshot_limit,
        watch.snapshot_buffer,
        "wall_unavailable",
    )
    .await?;
    let local_host = shared.hub_slot.push().map_or_else(
        || super::chat_safe::local_host().to_string(),
        |push| push.local_host().to_string(),
    );
    let states = super::tv_wall::HostStates {
        primary: local_host,
        satellites: hub
            .registry()
            .satellite_last_seen()
            .into_iter()
            .map(|s| super::tv_wall::SatelliteState {
                host: s.host,
                last_seen: s.last_seen,
            })
            .collect(),
        names_hosts: hub.tv_names_hosts(),
        repos: repo_rule(shared.hub_slot.push()),
    };
    let wall = super::tv_wall::build(
        &view,
        &states,
        &tv.profile,
        privacy,
        &tv.salt,
        chrono::Utc::now(),
    );
    Ok((wall, tv.version))
}

/// `POST /v1/watch/snapshot`: run the device's ordinary paired session in its
/// snapshot-only mode (the same `handle_client` the WebSocket bridge uses, under
/// `PeerTrust::Paired` for this device id, so its replay passes the same
/// `outbound` filter and sharing rules), collect what it writes, keep the types
/// on [`WATCH_SNAPSHOT_FRAMES`], cut to what the watch reads (`watch_trim`).
///
/// The end is deterministic: the session writes its replay, answers the start-up
/// list requests and returns, which closes the in-memory stream; reading to that
/// close is "replay complete". No sleep decides it.
async fn snapshot(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
) -> Reply {
    let registry = hub.registry();
    let all = match collect_device_view(
        hub,
        shared,
        device_id,
        watch.snapshot_limit,
        watch.snapshot_buffer,
        "snapshot_unavailable",
    )
    .await
    {
        Ok(all) => all,
        Err(reply) => return reply,
    };
    let features = all
        .first()
        .and_then(|f| f.get("features"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    // The session's own frames never include `push_waiting`; if one ever did it
    // would be for a push-less device, so it is dropped: ours is the only one.
    let mut frames: Vec<Value> = all
        .into_iter()
        .filter(|f| f.get("type").and_then(Value::as_str) != Some("push_waiting"))
        .filter(keep)
        .collect();
    // Without a running push engine a phone would be told nothing either: the
    // frame is then omitted and the watch shows "–".
    if let Some(push) = shared.hub_slot.push() {
        let waiting = push.waiting_for_watch(
            device_id,
            registry.companion_of(device_id).as_deref(),
            chrono::Utc::now(),
        );
        match serde_json::to_value(&waiting) {
            Ok(frame) => frames.push(frame),
            Err(e) => {
                warn!(device = %device_id, error = %e, "watch push_waiting frame not serialisable; omitted")
            }
        }
    }
    // Counts only: never a frame's content.
    info!(device = %device_id, frames = frames.len(), "watch snapshot served");
    debug!(device = %device_id, "watch snapshot complete");
    Reply::ok(super::watch_trim::watch_sized(json!({
        "v": 1,
        "as_of_ms": chrono::Utc::now().timestamp_millis().max(0),
        "features": features,
        "addresses": hub.watch_addresses(),
        "frames": frames,
    })))
}

/// Run `device_id`'s ordinary paired session in its snapshot-only mode (the same
/// `handle_client` the WebSocket bridge uses, under `PeerTrust::Paired`, so its
/// replay passes the same `outbound` filter and sharing rules) and collect every
/// frame it writes, the `welcome` first. The one collector a watch snapshot and
/// a voice summary share; each keeps only what it names.
///
/// `unavailable` is the error code when `limit` passes first.
pub(super) async fn collect_device_view(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    device_id: &str,
    limit: Duration,
    buffer: usize,
    unavailable: &'static str,
) -> Result<Vec<Value>, Reply> {
    let registry = hub.registry();
    // A revoke between the check and now: the same refusal as at the door.
    if !matches!(
        registry.standing(device_id),
        Some(super::devices::DeviceStanding::Active)
    ) {
        return Err(Reply::error(401, "revoked"));
    }
    // The same as a connect: it was seen.
    registry.touch(device_id);

    let (client_side, server_side) = tokio::io::duplex(buffer);
    let session = handle_client(
        server_side,
        PeerOrigin::Ws {
            device_id: device_id.to_string(),
            satellite: None,
            role_refused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            admitted: Arc::default(),
            snapshot: true,
            // A snapshot verb set has no rotation; its transport was noted.
            secure: false,
            admitted_token: String::new(),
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
    );
    // The session takes the session manager's lock synchronously, so it gets a
    // thread of its own: on a runtime worker a held lock can stall the timer
    // that enforces `limit`. Dropping `_cancel` ends it at its next await.
    let (_cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let runtime = tokio::runtime::Handle::current();
    let handler = tokio::task::spawn_blocking(move || {
        runtime.block_on(async {
            tokio::select! {
                _ = session => {}
                _ = cancelled => {}
            }
        })
    });
    let (mut rd, mut wr) = tokio::io::split(client_side);

    // What the phone sends at start: `Hello`, then `Subscribe` to everything.
    let hello = ClientMsg::Hello {
        client_id: "watch-snapshot".to_string(),
        protocol_version: super::protocol::PROTOCOL_VERSION,
        client_kind: None,
        client_build: None,
        capabilities: Vec::new(),
        role: None,
    };
    let subscribe = ClientMsg::Subscribe {
        topics: Vec::<Topic>::new(),
        renders_decisions: true,
        renders_approvals: false,
        capabilities: Vec::new(),
        operator_nonce: None,
        resume: Default::default(),
        seq_epoch: None,
    };
    // The start-up writes are inside the limit too: a session that cannot take
    // them is as stalled as one that cannot finish.
    let collected = tokio::time::timeout(limit, async {
        for msg in [&hello, &subscribe] {
            let bytes = serde_json::to_vec(msg).map_err(|_| ())?;
            write_frame(&mut wr, &bytes).await.map_err(|_| ())?;
        }
        let mut frames: Vec<Value> = Vec::new();
        while let Ok(bytes) = read_frame(&mut rd).await {
            if let Ok(frame) = serde_json::from_slice::<Value>(&bytes) {
                frames.push(frame);
            }
        }
        Ok::<_, ()>(frames)
    })
    .await;
    drop(wr);
    let Ok(all) = collected else {
        // Never wait on the handler: it may be blocked on that lock. Returning
        // drops `_cancel`, which ends it.
        warn!(device = %device_id, "a device view did not complete");
        return Err(Reply::error(503, unavailable));
    };
    let _ = handler.await;
    let Ok(all) = all else {
        return Err(Reply::error(400, "malformed"));
    };
    // A device that was refused at `Hello` (an unknown role) gets nothing.
    if all
        .first()
        .and_then(|f| f.get("type"))
        .and_then(Value::as_str)
        != Some("welcome")
    {
        return Err(Reply::error(401, "revoked"));
    }
    Ok(all)
}

// ── voice summary ─────────────────────────────────────────────────────────────

/// `POST /v1/voice/summary`: the voice profile for a phone or an iPad
/// (`docs/device-voice.md`). Read-only: it marks nothing read and changes no
/// push-engine state.
async fn voice_summary(
    hub: &Arc<DeviceHub>,
    shared: &Arc<WsShared>,
    watch: &WatchHttp,
    device_id: &str,
    body: &Value,
) -> Reply {
    let started = Instant::now();
    let now = chrono::Utc::now();
    let day_start_ms = body
        .get("day_start_ms")
        .and_then(Value::as_i64)
        .filter(|ms| *ms >= 0);
    // Read before the view: a list that lands after it must not vouch for it.
    // The manager's lock may be held, so this is off the runtime's thread and
    // inside the same bound as the view.
    let mgr = Arc::clone(&shared.session_mgr);
    let read = tokio::task::spawn_blocking(move || mgr.lock().unwrap().own_jobs_current());
    let Ok(Ok(jobs_current)) = tokio::time::timeout(watch.voice_limit, read).await else {
        return Reply::error(503, "summary_unavailable");
    };
    // The 5 s bound is the read above and the view: building from them is instant.
    let view = match collect_device_view(
        hub,
        shared,
        device_id,
        watch.voice_limit.saturating_sub(started.elapsed()),
        watch.snapshot_buffer,
        "summary_unavailable",
    )
    .await
    {
        Ok(view) => view,
        Err(reply) => return reply,
    };
    let push = shared.hub_slot.push();
    let waiting = push.map(|push| push.voice_waiting(device_id, now));
    let local_host = push.map_or_else(
        || super::chat_safe::local_host().to_string(),
        |push| push.local_host().to_string(),
    );
    let satellites = hub.registry().satellite_last_seen();
    let mut summary = super::voice_summary::build_with(
        &view,
        waiting,
        &satellites,
        &local_host,
        day_start_ms,
        now,
        repo_rule(push),
    );
    summary.jobs_current = jobs_current;
    // Counts and duration only: never a name, a frame or a body.
    info!(
        device = %device_id,
        now = summary.now.count,
        waiting = summary.waiting.count,
        decisions = summary.decisions.count,
        badge = ?summary.badge,
        ms = started.elapsed().as_millis() as u64,
        "voice summary served"
    );
    match serde_json::to_value(&summary) {
        Ok(body) => Reply::ok(body),
        Err(_) => Reply::error(503, "summary_unavailable"),
    }
}

// ── addresses ─────────────────────────────────────────────────────────────────

/// What a watch should try, in order: the configured `pair_host` first; then,
/// when the listener is bound to an unspecified address, every non-loopback,
/// non-link-local IP of the host's interfaces (IPv4 first); when it is bound to
/// a specific address, that address only. No host name but `pair_host`. `bound`
/// unknown: `pair_host` alone.
pub fn watch_addresses(
    pair_host: &str,
    bound: Option<IpAddr>,
    interfaces: &[IpAddr],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    push(pair_host.trim().to_string());
    match bound {
        Some(ip) if ip.is_unspecified() => {
            let usable = |ip: &&IpAddr| match ip {
                IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
                IpAddr::V6(v6) => {
                    !v6.is_loopback()
                        && !v6.is_unspecified()
                        // fe80::/10 is link-local.
                        && (v6.segments()[0] & 0xffc0) != 0xfe80
                }
            };
            for ip in interfaces.iter().filter(usable).filter(|i| i.is_ipv4()) {
                push(ip.to_string());
            }
            for ip in interfaces.iter().filter(usable).filter(|i| i.is_ipv6()) {
                push(ip.to_string());
            }
        }
        Some(ip) => push(ip.to_string()),
        None => {}
    }
    out
}

/// The IP addresses of this host's interfaces, from `getifaddrs`.
pub fn interface_ips() -> Vec<IpAddr> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` fills `list` with a linked list that `freeifaddrs`
    // releases; every pointer is checked for null and only read while it lives.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut cur = list;
        while !cur.is_null() {
            let entry = &*cur;
            let up = entry.ifa_flags & libc::IFF_UP as libc::c_uint != 0;
            if up && !entry.ifa_addr.is_null() {
                match i32::from((*entry.ifa_addr).sa_family) {
                    libc::AF_INET => {
                        let sin = &*(entry.ifa_addr as *const libc::sockaddr_in);
                        found.push(IpAddr::V4(std::net::Ipv4Addr::from(
                            sin.sin_addr.s_addr.to_ne_bytes(),
                        )));
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(entry.ifa_addr as *const libc::sockaddr_in6);
                        found.push(IpAddr::V6(std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                    }
                    _ => {}
                }
            }
            cur = entry.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_target_is_told_from_a_websocket_upgrade_on_its_first_bytes() {
        assert_eq!(
            classify(b"POST /v1/watch/snapshot HTTP/1.1\r\n"),
            Class::WatchPath
        );
        assert_eq!(
            classify(b"GET /v1/watch/snapshot HTTP/1.1\r\n"),
            Class::WatchPath
        );
        assert_eq!(classify(b"GET / HTTP/1.1\r\n"), Class::Ws);
        assert_eq!(classify(b"GET /v1/other HTTP/1.1\r\n"), Class::Ws);
        assert_eq!(classify(b"GET /v1/wa"), Class::Undecided);
        assert_eq!(classify(b"PO"), Class::Undecided);
        assert_eq!(classify(b"\x16\x03\x01"), Class::Ws, "not HTTP at all");
    }

    #[test]
    fn an_upgrade_header_sends_a_watch_path_to_the_websocket() {
        let with = b"GET /v1/watch/x HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\n\r\n";
        let without = b"POST /v1/watch/x HTTP/1.1\r\nHost: a\r\n\r\n";
        assert!(has_upgrade(with));
        assert!(!has_upgrade(without));
    }

    #[test]
    fn the_parser_refuses_what_is_not_a_plain_request() {
        let ok = b"POST /v1/watch/snapshot HTTP/1.1\r\nContent-Length: 2\r\n\r\n";
        assert!(parse_head(ok).is_ok());
        for bad in [
            &b"POST /v1/watch/snapshot HTTP/1.1\nContent-Length: 2\n\n"[..],
            b"POST /v1/watch/snapshot HTTP/2\r\n\r\n",
            b"POST /v1/watch/snapshot HTTP/1.1\r\n folded\r\n\r\n",
            b"POST /v1/watch/snapshot HTTP/1.1\r\nBad Header: x\r\n\r\n",
            b"POST  /v1/watch/snapshot HTTP/1.1\r\n\r\n",
            "POST /v1/watch/snapshot HTTP/1.1\r\nX: caf\u{e9}\r\n\r\n".as_bytes(),
        ] {
            assert!(parse_head(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn the_address_list_is_pair_host_then_the_listener_s_reachable_addresses() {
        let ifs: Vec<IpAddr> = [
            "127.0.0.1",
            "169.254.9.9",
            "192.168.1.20",
            "fe80::1",
            "fd00::5",
            "10.0.0.4",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let unspecified: IpAddr = "0.0.0.0".parse().unwrap();
        assert_eq!(
            watch_addresses("tokyo.home", Some(unspecified), &ifs),
            ["tokyo.home", "192.168.1.20", "10.0.0.4", "fd00::5"]
        );
        let specific: IpAddr = "10.0.0.4".parse().unwrap();
        assert_eq!(
            watch_addresses("10.0.0.4", Some(specific), &ifs),
            ["10.0.0.4"]
        );
        assert_eq!(
            watch_addresses("tokyo.home", Some(specific), &ifs),
            ["tokyo.home", "10.0.0.4"],
            "a specific bind is that address only"
        );
        assert_eq!(watch_addresses("tokyo.home", None, &ifs), ["tokyo.home"]);
    }

    #[test]
    fn a_watch_is_limited_to_thirty_requests_a_minute_and_told_when() {
        let watch = WatchHttp::default();
        let t0 = Instant::now();
        for _ in 0..REQUESTS_PER_MINUTE {
            assert!(watch.allow("w", Budget::Read, t0).is_ok());
        }
        assert!(watch.allow("w", Budget::Read, t0).is_err());
        assert!(watch.allow("other", Budget::Read, t0).is_ok(), "per device");
        assert!(
            watch.allow("w", Budget::Act, t0).is_ok(),
            "an action has its own budget"
        );
        assert!(watch
            .allow("w", Budget::Read, t0 + Duration::from_secs(61))
            .is_ok());
    }

    #[test]
    fn only_a_satellite_s_decision_is_kept() {
        let own = json!({"type": "decision_request", "tag": "t"});
        let hosted = json!({"type": "decision_request", "tag": "t", "host": "kobe"});
        assert!(!keep(&own));
        assert!(keep(&hosted));
        assert!(!keep(&json!({"type": "session_turns"})));
        assert!(keep(&json!({"type": "mother_jobs", "jobs": []})));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_to_a_client_that_never_reads_is_given_up_within_its_limit() {
        // Eight bytes of room, and nobody reading: the reply cannot be written.
        let (mut server_side, _never_read) = tokio::io::duplex(8);
        let reply = Reply::ok(json!({"padding": "a body much longer than eight bytes"}));
        let started = tokio::time::Instant::now();
        tokio::time::timeout(
            Duration::from_secs(5),
            write_reply(&mut server_side, &reply, Duration::from_millis(50)),
        )
        .await
        .expect("write_reply never returned: it has no deadline of its own");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "it took {:?} for a 50 ms limit",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_reply_to_a_client_that_reads_is_written_whole_and_the_stream_is_closed() {
        use tokio::io::AsyncReadExt;
        let (mut server_side, mut client_side) = tokio::io::duplex(8);
        let reply = Reply::too_many(7);
        let want = reply.bytes();
        let writer = write_reply(&mut server_side, &reply, Duration::from_secs(5));
        let reader = async {
            let mut got = Vec::new();
            // Ends only when the writer closes its side.
            client_side.read_to_end(&mut got).await.unwrap();
            got
        };
        let (_, got) = tokio::join!(writer, reader);
        assert_eq!(got, want);
    }
}
