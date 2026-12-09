//! The watch's HTTP path, on the device listener's own port.
//!
//! A watchOS app may use HTTP(S) through `URLSession`, but WebSockets and every
//! other low-level connection are blocked for it, so a watch cannot speak the
//! phone's `ws://`. It talks plain HTTP to the **same listener and port**
//! (`ws::serve` peeks the request head and routes a `/v1/watch/…` request
//! here): no new port, no new bind, no new interface. Whatever can reach the
//! phone's `ws://` can reach this, and nothing else; plain HTTP with a bearer
//! token is the same exposure the operator accepted for `ws://` (decision D8).
//!
//! Two endpoints, HTTP/1.1, one request per connection (`Connection: close`),
//! JSON in and out, `Cache-Control: no-store`:
//!
//! * `POST /v1/watch/pair`: no token; redeems a pairing code as kind `watch`
//!   (never chosen by the client).
//! * `POST /v1/watch/snapshot`: a watch's token; one read-only snapshot of what
//!   the same device's WebSocket connect replay would carry, restricted to
//!   [`WATCH_SNAPSHOT_FRAMES`].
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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant as TokioInstant;
use tracing::{debug, info, warn};

use super::codec::{read_frame, write_frame};
use super::device_hub::DeviceHub;
use super::devices::{DeviceKind, PairRefusedReason, TokenCheck};
use super::protocol::{ClientMsg, Topic};
use super::server::{handle_client, PeerOrigin};
use super::ws::{UnauthSlot, UpgradeLimiter, WsShared};

/// The longest request head (request line and headers) accepted.
pub const MAX_HEAD_BYTES: usize = 8 * 1024;
/// The longest request body accepted.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Authenticated requests one watch may make in a minute.
pub const REQUESTS_PER_MINUTE: usize = 30;
const WINDOW: Duration = Duration::from_secs(60);
/// How long a snapshot may take once its request is read: a safety net, never
/// how a snapshot is known to be complete (the session ending is).
pub(super) const SNAPSHOT_LIMIT: Duration = Duration::from_secs(30);
/// The in-memory pipe a snapshot's session writes into.
pub(super) const SNAPSHOT_BUFFER: usize = 256 * 1024;

const PATH_PREFIX: &str = "/v1/watch/";
const PATH_PAIR: &str = "/v1/watch/pair";
const PATH_SNAPSHOT: &str = "/v1/watch/snapshot";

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
///   work-host rule.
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
    let want = PATH_PREFIX.as_bytes();
    let n = rest.len().min(want.len());
    if rest[..n] != want[..n] {
        Class::Ws
    } else if rest.len() >= want.len() {
        Class::WatchPath
    } else {
        Class::Undecided
    }
}

/// The index just past the blank line that ends a head, if `bytes` has one.
fn head_end(bytes: &[u8]) -> Option<usize> {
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
        match classify(&buf[..n]) {
            Class::Ws => return Ok(Route::Ws),
            Class::Undecided => {}
            Class::WatchPath => match head_end(&buf[..n]) {
                Some(end) if end <= MAX_HEAD_BYTES => {
                    return Ok(if has_upgrade(&buf[..end]) {
                        Route::Ws
                    } else {
                        Route::Http
                    });
                }
                // Too big, or not ended yet inside the limit.
                _ if n > MAX_HEAD_BYTES => return Ok(Route::Http),
                _ => {}
            },
        }
        // Nothing more to decide on yet: wait for more bytes (the caller's
        // deadline ends a client that never sends them).
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ── limits ────────────────────────────────────────────────────────────────────

/// What the watch HTTP path keeps between requests: each watch's recent
/// requests, for its rate limit.
pub struct WatchHttp {
    hits: Mutex<HashMap<String, VecDeque<Instant>>>,
    snapshot_limit: Duration,
    snapshot_buffer: usize,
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
            snapshot_buffer: limits.watch_snapshot_buffer,
            write_timeout: limits.handshake_timeout,
        }
    }

    /// Count a request of `device_id`; `Err(seconds)` is how long until it may
    /// make another once it is over [`REQUESTS_PER_MINUTE`].
    pub fn allow(&self, device_id: &str, now: Instant) -> Result<(), u64> {
        let mut hits = self.hits.lock().unwrap();
        hits.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = hits.entry(device_id.to_string()).or_default();
        if q.len() >= REQUESTS_PER_MINUTE {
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
struct Reply {
    status: u16,
    body: Value,
    retry_after: Option<u64>,
}

impl Reply {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            retry_after: None,
        }
    }

    fn error(status: u16, error: &str) -> Self {
        Self {
            status,
            body: json!({ "error": error }),
            retry_after: None,
        }
    }

    fn too_many(retry_after: u64) -> Self {
        Self {
            status: 429,
            body: json!({ "error": "rate_limited" }),
            retry_after: Some(retry_after),
        }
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
async fn write_reply<W: AsyncWriteExt + Unpin>(stream: &mut W, reply: &Reply, limit: Duration) {
    let _ = tokio::time::timeout(limit, async {
        let _ = stream.write_all(&reply.bytes()).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
    })
    .await;
}

// ── serving ───────────────────────────────────────────────────────────────────

/// Read a request head off the socket (consuming it). `Ok(None)`: the peer
/// closed. `Err(reply)`: it is too big. Bytes read past the blank line are the
/// start of the body and are returned.
async fn read_head(
    stream: &mut TcpStream,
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
    mut stream: TcpStream,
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
    write_reply(&mut stream, &reply, watch.write_timeout).await;
    Ok(())
}

/// Everything after the head is read; `None` cuts the connection unanswered.
#[allow(clippy::too_many_arguments)]
async fn handle(
    stream: &mut TcpStream,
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
    if !head.target.starts_with(PATH_PREFIX)
        || !matches!(head.target.as_str(), PATH_PAIR | PATH_SNAPSHOT)
    {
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
        let reply = pair(hub, &body);
        drop(slot);
        return Some(reply);
    }

    // The snapshot: a watch's token. An address already over the unauthenticated
    // limit is refused before the token is looked at, so a guesser at the limit
    // cannot tell a right token from a wrong one.
    if limiter.over_limit(ip, Instant::now()) {
        return Some(Reply::too_many(60));
    }
    let token = match bearer(&head) {
        Ok(t) => t,
        Err(reply) => return Some(reply),
    };
    let id = match token.map(|t| hub.registry().validate(t)) {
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
    if hub.registry().kind_of(&id) != Some(DeviceKind::Watch) {
        // This surface is for watches only.
        return Some(Reply::error(403, "not_a_watch"));
    }
    // Authenticated: no longer counted against the unauthenticated caps.
    drop(slot);
    if let Err(secs) = watch.allow(&id, Instant::now()) {
        return Some(Reply::too_many(secs));
    }
    let body = read_body(stream, leftover, length, deadline).await?;
    if !serde_json::from_slice::<Value>(&body).is_ok_and(|v| v.is_object()) {
        return Some(Reply::error(400, "malformed"));
    }
    Some(snapshot(hub, shared, watch, &id).await)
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
    stream: &mut TcpStream,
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
fn pair(hub: &DeviceHub, body: &[u8]) -> Reply {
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
    match hub.pair_watch_http(code) {
        Ok(paired) => Reply::ok(json!({
            "device_id": paired.device_id,
            "token": paired.token.0,
            "primary": {
                "name": primary_name(),
                "port": hub.ws_port(),
                "addresses": hub.watch_addresses(),
            },
        })),
        Err(PairRefusedReason::Expired) => Reply::error(410, "expired"),
        Err(PairRefusedReason::Invalid) => Reply::error(400, "invalid"),
    }
}

/// This Mac's name for the watch to show.
fn primary_name() -> String {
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

/// `POST /v1/watch/snapshot`: run the device's ordinary paired session in its
/// snapshot-only mode (the same `handle_client` the WebSocket bridge uses, under
/// `PeerTrust::Paired` for this device id, so its replay passes the same
/// `outbound` filter and sharing rules), collect what it writes, keep the types
/// on [`WATCH_SNAPSHOT_FRAMES`].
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
    // A revoke between the check and now: the same refusal as at the door.
    if !matches!(
        registry.standing(device_id),
        Some(super::devices::DeviceStanding::Active)
    ) {
        return Reply::error(401, "revoked");
    }
    // The same as a connect: it was seen.
    registry.touch(device_id);

    let (client_side, server_side) = tokio::io::duplex(watch.snapshot_buffer);
    let handler = tokio::spawn(handle_client(
        server_side,
        PeerOrigin::Ws {
            device_id: device_id.to_string(),
            satellite: None,
            role_refused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            admitted: Arc::default(),
            snapshot: true,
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
    let (mut rd, mut wr) = tokio::io::split(client_side);

    // What the phone sends at start: `Hello`, then `Subscribe` to everything.
    let hello = ClientMsg::Hello {
        client_id: "watch-snapshot".to_string(),
        protocol_version: super::protocol::PROTOCOL_VERSION,
        client_kind: None,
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
    let collected = tokio::time::timeout(watch.snapshot_limit, async {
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
        // Never wait on a handler that may be blocked writing: end it.
        handler.abort();
        let _ = handler.await;
        warn!(device = %device_id, "a watch snapshot did not complete");
        return Reply::error(503, "snapshot_unavailable");
    };
    let _ = handler.await;
    let Ok(all) = all else {
        return Reply::error(400, "malformed");
    };
    // A device that was refused at `Hello` (an unknown role) gets nothing.
    if all
        .first()
        .and_then(|f| f.get("type"))
        .and_then(Value::as_str)
        != Some("welcome")
    {
        return Reply::error(401, "revoked");
    }
    let features = all
        .first()
        .and_then(|f| f.get("features"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let frames: Vec<Value> = all.into_iter().filter(keep).collect();
    // Counts only: never a frame's content.
    info!(device = %device_id, frames = frames.len(), "watch snapshot served");
    debug!(device = %device_id, "watch snapshot complete");
    Reply::ok(json!({
        "v": 1,
        "as_of_ms": chrono::Utc::now().timestamp_millis().max(0),
        "features": features,
        "addresses": hub.watch_addresses(),
        "frames": frames,
    }))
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
            assert!(watch.allow("w", t0).is_ok());
        }
        assert!(watch.allow("w", t0).is_err());
        assert!(watch.allow("other", t0).is_ok(), "per device");
        assert!(watch.allow("w", t0 + Duration::from_secs(61)).is_ok());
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
        let ((), got) = tokio::join!(writer, reader);
        assert_eq!(got, want);
    }
}
