//! T2: a satellite's pinned `wss://` uplink to its primary, from outside.
//!
//! Real rustls handshakes against the real listener (`tests/support/ws_rig.rs`
//! with a TLS identity, `tests/support/tls_rig.rs`), real satellites
//! (`Server::bind` + `bind_uplink_with_timings`), and hand-written servers for
//! what a real primary never does: one that presents another key, one that
//! presents the pinned certificate but signs with another key, one that shows a
//! long-expired certificate under another name for the right key, and a
//! scripted uplink primary that records every upgrade's bearer token and every
//! frame. A TCP proxy sits in front of a primary where a test needs to count
//! connection attempts, cut a live link, or swap the server behind one port.
//!
//! The trust rule under test: the satellite takes the primary's pin only from
//! the operator (the CLI flag or config), never from a frame; once pinned the
//! uplink is `wss://` only and never falls back to `ws://`; a pin mismatch is
//! loud ("key changed"), never "unreachable".
//!
//! Cases (the plan's numbers):
//! 1. a pinned uplink is admitted and carries publish, device verbs and a
//!    routed attach;
//! 2. a wrong key: no request reaches it, `key_changed` (sticky), backoff,
//!    heals when the right key returns;
//! 3. the handshake signature is checked with the pinned key;
//! 4. `ws://` + pin and an unusable pin never dial; `wss://` without a pin is
//!    public roots (a self-signed primary is refused);
//! 5. `uplink pair --pin`;
//! 6. `uplink secure` (the order of its writes, refusals in words);
//! 7. the daemon after `uplink secure`: restart needed, promotion, the one
//!    fallback to the previous token, close 4002, never a rotate of its own;
//! 8. the relay of a pairing link to the local Mac carries the satellite's own
//!    pin, never the primary's;
//! 9. mixed versions: plaintext as before, 426 under `require_tls`, a silent
//!    close is unreachable;
//! 10. no token, code, key or frame text in any log line.
//!
//! Each test names the mutation(s) it kills (`Kills:`).

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use nostromo::config::{Config, SatelliteSetup, UplinkConfig, UplinkTransport};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, LastTransport, PairOutcomeKind, SatelliteAdmin};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{ClientMsg, HelloRole, ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::tls::{self, ConnectFail, Identity, PinError, Probe, TlsState};
use nostromo::ipc::uplink::UplinkTimings;
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use nostromo::uplink_cli::{self, PairArgs, SecureArgs, SecureStep, EXIT_FAILED, EXIT_USAGE};
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SigningKey};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/tls_rig.rs"]
mod tls_rig;
#[path = "support/watch_rig.rs"]
mod watch;
use tls_rig::*;

// ── constants and small helpers ───────────────────────────────────────────────

/// Long enough for the uplink's backoff (1 s, 2 s, 4 s, ...) to try a few times.
const LONG: Duration = Duration::from_secs(20);

/// The satellite name every test uses.
const HOST: &str = "sat";

/// Short connect and welcome deadlines, so a failed attempt is quick.
fn timings() -> UplinkTimings {
    UplinkTimings {
        connect: Duration::from_secs(3),
        welcome: Duration::from_secs(3),
        ..Default::default()
    }
}

/// Poll `cond` every 20 ms until it holds, or fail after `within`.
async fn wait_for(what: &str, within: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < within,
            "timed out after {within:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The pin of the fixed key in `tests/fixtures/tls/pin-vector.json` (no
/// daemon's key), and its fingerprint.
fn vector() -> (String, String) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tls/pin-vector.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    (
        v["pin"].as_str().unwrap().to_string(),
        v["fingerprint"].as_str().unwrap().to_string(),
    )
}

/// The base64url part of a pin (what `fp=` carries).
fn pin_part(pin: &str) -> &str {
    pin.strip_prefix("sha256/").expect("a sha256/ pin")
}

/// The fingerprint of a `sha256/…` pin, from the formula (first 8 bytes of the
/// digest, upper-case hex, four groups), never from the daemon.
fn fp_of_pin(pin: &str) -> String {
    let d = URL_SAFE_NO_PAD.decode(pin_part(pin)).expect("base64url");
    let h: String = d[..8].iter().map(|b| format!("{b:02X}")).collect();
    format!("{} {} {} {}", &h[..4], &h[4..8], &h[8..12], &h[12..])
}

/// `4F2A 91C3 7B10 E5D2`: 16 upper-case hex digits in four groups.
fn is_fingerprint(s: &str) -> bool {
    let groups: Vec<&str> = s.split(' ').collect();
    groups.len() == 4
        && groups.iter().all(|g| {
            g.len() == 4
                && g.chars()
                    .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
        })
}

fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn wss(port: u16) -> String {
    format!("wss://127.0.0.1:{port}")
}

fn ws(port: u16) -> String {
    format!("ws://127.0.0.1:{port}")
}

fn fail_of(r: Result<tls::UplinkWs, ConnectFail>) -> Option<ConnectFail> {
    r.err()
}

// ── TLS identities and hand-built servers ─────────────────────────────────────

/// A TLS identity in a temp dir of its own: another server's key.
struct Key {
    identity: Identity,
    key_pem: String,
    _dir: TempDir,
}

fn new_key() -> Key {
    let dir = TempDir::new().unwrap();
    let tls_dir = dir.path().join("tls");
    let loaded = tls::load_or_create(&tls_dir, Utc::now()).expect("an identity");
    let key_pem = std::fs::read_to_string(tls_dir.join(tls::KEY_FILE)).unwrap();
    Key {
        identity: loaded.identity,
        key_pem,
        _dir: dir,
    }
}

/// The rig's own key, PEM.
fn rig_key_pem(rig: &Rig) -> String {
    std::fs::read_to_string(tls_dir(rig).join(tls::KEY_FILE)).unwrap()
}

fn key_der(pem: &str) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_body_der(pem)))
}

fn signing_key(pem: &str) -> Arc<dyn SigningKey> {
    rustls::crypto::ring::default_provider()
        .key_provider
        .load_private_key(key_der(pem))
        .expect("a usable P-256 key")
}

/// Presents one fixed certificate chain and signs with one fixed key, whether
/// or not they belong together.
#[derive(Debug)]
struct Fixed(Arc<CertifiedKey>);

impl ResolvesServerCert for Fixed {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// A TLS 1.3 acceptor (ALPN `http/1.1`) that presents `cert_der` and signs the
/// handshake with `signing`.
fn acceptor_presenting(cert_der: Vec<u8>, signing: Arc<dyn SigningKey>) -> TlsAcceptor {
    let certified = Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(cert_der)],
        signing,
    ));
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_cert_resolver(Arc::new(Fixed(certified)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsAcceptor::from(Arc::new(config))
}

/// The acceptor the daemon itself would build for `identity`.
fn acceptor_of(identity: &Identity) -> TlsAcceptor {
    TlsState::new(identity.clone()).acceptor().clone()
}

/// A certificate for the key in `key_pem` under another name, expired since
/// 2002: what a reissue (or anyone holding the key) may present.
fn odd_expired_cert(key_pem: &str) -> Vec<u8> {
    let pair = rcgen::KeyPair::from_pem(key_pem).expect("the key");
    let mut params =
        rcgen::CertificateParams::new(vec!["evil.example".to_string()]).expect("params");
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "not-nostromo");
    params.distinguished_name = dn;
    params.not_before = rcgen::date_time_ymd(2001, 1, 1);
    params.not_after = rcgen::date_time_ymd(2002, 1, 1);
    params
        .self_signed(&pair)
        .expect("a certificate")
        .der()
        .to_vec()
}

/// A TLS client through `tls::pinned_client_config`, by IP (no SNI).
async fn pinned_handshake(
    port: u16,
    pin: &str,
) -> (
    std::io::Result<tokio_rustls::client::TlsStream<TcpStream>>,
    Arc<tls::PinnedVerifier>,
) {
    let verifier = tls::PinnedVerifier::new(pin).expect("a usable pin");
    let config = tls::pinned_client_config(Arc::clone(&verifier));
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let name = ServerName::try_from("127.0.0.1".to_string()).unwrap();
    let r = tokio::time::timeout(
        READ_TIMEOUT,
        tokio_rustls::TlsConnector::from(config).connect(name, tcp),
    )
    .await
    .unwrap_or_else(|_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "handshake",
        ))
    });
    (r, verifier)
}

// ── a scripted primary ────────────────────────────────────────────────────────

#[derive(Default)]
struct Seen {
    /// Every TCP connection accepted.
    accepts: Vec<Instant>,
    /// TLS handshakes completed (the client accepted the key and finished).
    handshakes: usize,
    /// WebSocket upgrades: when, and the bearer token they carried.
    upgrades: Vec<(Instant, Option<String>)>,
    /// Every frame the client sent, as JSON.
    frames: Vec<Value>,
    /// Application bytes read after a TLS handshake (bare mode).
    app_bytes: usize,
}

enum Down {
    Text(String),
    Close(u16, &'static str),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Speak WebSocket and the uplink protocol.
    Ws,
    /// Only the TLS handshake (if any), then count what arrives.
    Bare,
}

#[derive(Clone)]
struct FakeShared {
    seen: Arc<Mutex<Seen>>,
    down: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Down>>>,
    refuse: Arc<Mutex<Vec<String>>>,
    rotate_refusal: Arc<Mutex<Option<String>>>,
}

/// A stand-in primary on 127.0.0.1: TLS with `acceptor` (or plaintext), and in
/// `Mode::Ws` a WebSocket server that answers `hello` with a Welcome (or
/// `unauthorized` for a refused token), a `device_rotate_token` with
/// `rotate_refusal`, and sends whatever the test queues.
struct FakePrimary {
    port: u16,
    shared: FakeShared,
    to_sat: tokio::sync::mpsc::UnboundedSender<Down>,
}

async fn fake_primary(acceptor: Option<TlsAcceptor>, mode: Mode) -> FakePrimary {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (to_sat, down) = tokio::sync::mpsc::unbounded_channel();
    let shared = FakeShared {
        seen: Arc::new(Mutex::new(Seen::default())),
        down: Arc::new(tokio::sync::Mutex::new(down)),
        refuse: Arc::new(Mutex::new(Vec::new())),
        rotate_refusal: Arc::new(Mutex::new(None)),
    };
    let s = shared.clone();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            s.seen.lock().unwrap().accepts.push(Instant::now());
            let s = s.clone();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                match acceptor {
                    Some(a) => {
                        let Ok(Ok(stream)) =
                            tokio::time::timeout(Duration::from_secs(5), a.accept(tcp)).await
                        else {
                            return;
                        };
                        s.seen.lock().unwrap().handshakes += 1;
                        serve(stream, mode, s).await;
                    }
                    None => serve(tcp, mode, s).await,
                }
            });
        }
    });
    FakePrimary {
        port,
        shared,
        to_sat,
    }
}

fn msg_of(v: &Value) -> (&Value, bool) {
    match v.get("uplink") {
        Some(_) => (&v["msg"], true),
        None => (v, false),
    }
}

fn wrap(msg: Value, framed: bool) -> String {
    if framed {
        json!({"uplink": "server", "msg": msg}).to_string()
    } else {
        msg.to_string()
    }
}

async fn serve<S>(mut stream: S, mode: Mode, s: FakeShared)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if mode == Mode::Bare {
        let mut buf = [0u8; 4096];
        loop {
            match tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
                Ok(Ok(n)) => s.seen.lock().unwrap().app_bytes += n,
            }
        }
    }
    let bearer: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let b2 = Arc::clone(&bearer);
    let seen = Arc::clone(&s.seen);
    let cb = move |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                   resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
        let token = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim_start_matches("Bearer ").to_string());
        *b2.lock().unwrap() = token.clone();
        seen.lock().unwrap().upgrades.push((Instant::now(), token));
        Ok(resp)
    };
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, cb).await else {
        return;
    };
    let token = bearer.lock().unwrap().clone();
    let mut welcomed = false;
    loop {
        let down = Arc::clone(&s.down);
        tokio::select! {
            frame = ws.next() => match frame {
                Some(Ok(Message::Text(t))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    s.seen.lock().unwrap().frames.push(v.clone());
                    let (msg, framed) = msg_of(&v);
                    let ty = msg["type"].as_str().unwrap_or("").to_string();
                    if ty == "hello" && !welcomed {
                        let refused = token
                            .as_ref()
                            .is_some_and(|t| s.refuse.lock().unwrap().contains(t));
                        if refused {
                            let _ = ws
                                .send(Message::Text(
                                    json!({"type": "unauthorized", "reason": "unknown"}).to_string(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Close(Some(CloseFrame {
                                    code: CloseCode::from(CLOSE_UNAUTHORIZED),
                                    reason: "unauthorized".into(),
                                })))
                                .await;
                            continue;
                        }
                        welcomed = true;
                        let welcome = json!({
                            "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                            "daemon_pid": 1, "features": ["uplink", "hosts", "tls_v1"],
                        });
                        let _ = ws.send(Message::Text(wrap(welcome, framed))).await;
                    } else if ty == "device_rotate_token" {
                        let reason = s.rotate_refusal.lock().unwrap().clone();
                        if let Some(reason) = reason {
                            let answer = json!({
                                "type": "device_admin_error",
                                "request_id": msg["request_id"].clone(),
                                "reason": reason,
                            });
                            let _ = ws.send(Message::Text(wrap(answer, framed))).await;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
            d = async move { down.lock().await.recv().await } => match d {
                Some(Down::Text(t)) => {
                    let _ = ws.send(Message::Text(t)).await;
                }
                Some(Down::Close(code, reason)) => {
                    let _ = ws
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: reason.into(),
                        })))
                        .await;
                }
                None => return,
            },
        }
    }
}

impl FakePrimary {
    fn accepts(&self) -> usize {
        self.shared.seen.lock().unwrap().accepts.len()
    }

    fn accept_times(&self) -> Vec<Instant> {
        self.shared.seen.lock().unwrap().accepts.clone()
    }

    fn handshakes(&self) -> usize {
        self.shared.seen.lock().unwrap().handshakes
    }

    fn upgrades(&self) -> Vec<(Instant, Option<String>)> {
        self.shared.seen.lock().unwrap().upgrades.clone()
    }

    fn bearers(&self) -> Vec<Option<String>> {
        self.upgrades().into_iter().map(|(_, b)| b).collect()
    }

    fn frames(&self) -> Vec<Value> {
        self.shared.seen.lock().unwrap().frames.clone()
    }

    fn app_bytes(&self) -> usize {
        self.shared.seen.lock().unwrap().app_bytes
    }

    fn refuse(&self, tokens: &[&str]) {
        *self.shared.refuse.lock().unwrap() = tokens.iter().map(|t| t.to_string()).collect();
    }

    fn refuse_rotation_with(&self, reason: &str) {
        *self.shared.rotate_refusal.lock().unwrap() = Some(reason.to_string());
    }

    fn send(&self, frame: &UplinkFrame) {
        self.to_sat
            .send(Down::Text(serde_json::to_string(frame).unwrap()))
            .unwrap();
    }

    fn send_raw(&self, text: &str) {
        self.to_sat.send(Down::Text(text.to_string())).unwrap();
    }

    fn close_with(&self, code: u16, reason: &'static str) {
        self.to_sat.send(Down::Close(code, reason)).unwrap();
    }

    async fn wait_frame(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            if let Some(f) = self.frames().into_iter().find(|f| pred(f)) {
                return f;
            }
            assert!(
                start.elapsed() < LONG,
                "waiting for {what}; got {:#?}",
                self.frames()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Mutation "rotate sent without a code": the daemon never asks to rotate
    /// on its own.
    fn assert_no_rotate(&self) {
        let rotates: Vec<Value> = self
            .frames()
            .into_iter()
            .filter(|f| msg_of(f).0["type"] == "device_rotate_token")
            .collect();
        assert!(
            rotates.is_empty(),
            "the daemon asked to rotate its token on its own: {rotates:?}"
        );
    }
}

fn frame_type_is(f: &Value, ty: &str) -> bool {
    msg_of(f).0["type"] == ty
}

// ── a TCP proxy: count attempts, cut links, swap the server behind a port ─────

struct Proxy {
    port: u16,
    target: Arc<AtomicU16>,
    /// One entry per connection: when, and the first bytes the client sent.
    conns: Arc<Mutex<Vec<(Instant, Vec<u8>)>>>,
    kill: Arc<tokio::sync::watch::Sender<u64>>,
}

async fn proxy_to(target: u16) -> Proxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = Arc::new(AtomicU16::new(target));
    let conns: Arc<Mutex<Vec<(Instant, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));
    let (kill, _) = tokio::sync::watch::channel(0u64);
    let kill = Arc::new(kill);
    let (t2, c2, k2) = (Arc::clone(&target), Arc::clone(&conns), Arc::clone(&kill));
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                return;
            };
            let idx = {
                let mut c = c2.lock().unwrap();
                c.push((Instant::now(), Vec::new()));
                c.len() - 1
            };
            let mut kill_rx = k2.subscribe();
            let to = t2.load(Ordering::SeqCst);
            let record = Arc::clone(&c2);
            tokio::spawn(async move {
                let Ok(server) = TcpStream::connect(("127.0.0.1", to)).await else {
                    return;
                };
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                let up = async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        let n = match cr.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        {
                            let mut c = record.lock().unwrap();
                            let bytes = &mut c[idx].1;
                            if bytes.len() < 65536 {
                                bytes.extend_from_slice(&buf[..n]);
                            }
                        }
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = sw.shutdown().await;
                };
                let down = async move {
                    let _ = tokio::io::copy(&mut sr, &mut cw).await;
                    let _ = cw.shutdown().await;
                };
                tokio::select! {
                    _ = async { tokio::join!(up, down) } => {}
                    _ = kill_rx.changed() => {}
                }
            });
        }
    });
    Proxy {
        port,
        target,
        conns,
        kill,
    }
}

impl Proxy {
    fn set_target(&self, port: u16) {
        self.target.store(port, Ordering::SeqCst);
    }

    /// Cut every live connection through the proxy.
    fn kill_all(&self) {
        self.kill.send_modify(|g| *g += 1);
    }

    fn count(&self) -> usize {
        self.conns.lock().unwrap().len()
    }

    fn times(&self) -> Vec<Instant> {
        self.conns.lock().unwrap().iter().map(|(t, _)| *t).collect()
    }

    fn client_bytes(&self) -> Vec<Vec<u8>> {
        self.conns
            .lock()
            .unwrap()
            .iter()
            .map(|(_, b)| b.clone())
            .collect()
    }
}

fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

// ── a satellite ───────────────────────────────────────────────────────────────

struct Sat {
    server: Server,
    socket: PathBuf,
    session_mgr: Arc<Mutex<SessionManager>>,
    _tmp: TempDir,
}

fn setup(url: &str, pin: Option<&str>, token_path: &Path) -> SatelliteSetup {
    SatelliteSetup {
        host: HOST.to_string(),
        uplink: UplinkConfig {
            share_pictures: true,
            url: url.to_string(),
            token_path: token_path.to_path_buf(),
            egress: Egress::Personal,
            phi_repos: vec![],
            phi_repos_exempt: vec![],
            publish_topics: None,
            device_admin: SatelliteAdmin::Full,
            share_transcripts: true,
            pin: pin.map(str::to_string),
        },
        phi_repos: vec!["admin-portal".into(), "referral-monitor".into()],
    }
}

/// A satellite daemon (its own Unix socket and `bind_uplink`) dialing `url`
/// with `pin`, its token read from `token_path` (written by the caller).
fn start_sat(url: &str, pin: Option<&str>, token_path: &Path) -> Sat {
    start_sat_with_config_path(url, pin, token_path, None)
}

/// [`start_sat`], the daemon also told where its `config.toml` is (what
/// nostromd does), so it can tell "restart" from "secure again".
fn start_sat_with_config_path(
    url: &str,
    pin: Option<&str>,
    token_path: &Path,
    config_path: Option<&Path>,
) -> Sat {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("ids.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let perri = tmp.path().join("perri");
    let server = Server::bind(
        &socket,
        Arc::clone(&session_mgr),
        perri.clone(),
        Arc::clone(&decisions),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind the satellite's socket");
    if let Some(path) = config_path {
        server.set_uplink_config_path(path.to_path_buf());
    }
    server.bind_uplink_with_timings(
        setup(url, pin, token_path),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        decisions,
        timings(),
    );
    Sat {
        server,
        socket,
        session_mgr,
        _tmp: tmp,
    }
}

/// A local client of the satellite following `devices` (what the Mac's Devices
/// screen is).
async fn follower(sat: &Sat) -> Conn {
    Rig::unix_at(&sat.socket, vec![Topic::Devices]).await
}

/// Every `uplink_security_state` the follower was sent, in order.
fn security_states(conn: &Conn) -> Vec<Value> {
    conn.raw
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r).ok())
        .filter(|v| v["type"] == "uplink_security_state")
        .collect()
}

fn latest_security(conn: &Conn) -> Option<Value> {
    security_states(conn).pop()
}

/// Wait until the follower's latest `uplink_security_state` says `want`.
async fn wait_security(conn: &mut Conn, want: &str, within: Duration) -> Value {
    let start = Instant::now();
    loop {
        if let Some(v) = latest_security(conn) {
            if v["uplink_security"] == want {
                return v;
            }
        }
        assert!(
            start.elapsed() < within,
            "the local Mac was never told `{want}` within {within:?}; it was told: {:?}",
            security_states(conn)
        );
        conn.sync().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The token file, its siblings and config.toml, in a temp dir.
struct Files {
    _dir: TempDir,
    token: PathBuf,
    config: PathBuf,
}

impl Files {
    fn new() -> Files {
        let dir = TempDir::new().unwrap();
        let token = dir.path().join("uplink-token");
        let config = dir.path().join("config.toml");
        Files {
            _dir: dir,
            token,
            config,
        }
    }

    /// With `token` in the token file and a config naming `url`.
    fn with(token: &str, url: &str) -> Files {
        let f = Files::new();
        uplink_cli::write_token(&f.token, token).unwrap();
        std::fs::write(&f.config, config_text(url, &f.token)).unwrap();
        f
    }

    fn previous(&self) -> PathBuf {
        uplink_cli::previous_token_path(&self.token)
    }

    fn marker(&self) -> PathBuf {
        uplink_cli::secured_marker_path(&self.token)
    }

    fn token_now(&self) -> Option<String> {
        read_trimmed(&self.token)
    }

    fn previous_now(&self) -> Option<String> {
        read_trimmed(&self.previous())
    }

    fn config_now(&self) -> String {
        std::fs::read_to_string(&self.config).unwrap_or_default()
    }

    /// Everything on disk, to compare before and after a refusal.
    fn snapshot(&self) -> (Option<String>, Option<String>, bool, String) {
        (
            self.token_now(),
            self.previous_now(),
            self.marker().exists(),
            self.config_now(),
        )
    }

    /// Write what `uplink secure` leaves behind: the new token, the old one as
    /// previous, the marker.
    fn as_secure_left_them(&self, new: &str, old: &str) {
        use std::os::unix::fs::PermissionsExt;
        uplink_cli::write_token(&self.previous(), old).unwrap();
        std::fs::write(self.marker(), b"").unwrap();
        std::fs::set_permissions(self.marker(), std::fs::Permissions::from_mode(0o600)).unwrap();
        uplink_cli::write_token(&self.token, new).unwrap();
    }
}

fn read_trimmed(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// A satellite's config.toml with comments and keys `uplink secure` and
/// `uplink pair --pin` must keep.
fn config_text(url: &str, token_path: &Path) -> String {
    format!(
        "# this satellite's own settings\nhost_name = \"{HOST}\"\n\n[uplink]\n# where the primary listens\nurl = \"{url}\"\ntoken_path = \"{}\"\negress = \"personal\"\nshare_transcripts = false\n",
        token_path.display()
    )
}

fn uplink_table(config: &Path) -> toml::Table {
    let doc: toml::Table = toml::from_str(&std::fs::read_to_string(config).unwrap()).unwrap();
    doc["uplink"].as_table().expect("[uplink]").clone()
}

/// The config points the uplink at `url` pinned to `pin`, and kept the rest.
fn assert_config_pinned(config: &Path, url: &str, pin: &str) {
    let text = std::fs::read_to_string(config).unwrap();
    let uplink = uplink_table(config);
    assert_eq!(uplink["url"].as_str(), Some(url), "{text}");
    assert_eq!(uplink["pin"].as_str(), Some(pin), "{text}");
    assert_eq!(uplink["egress"].as_str(), Some("personal"), "{text}");
    assert_eq!(uplink["share_transcripts"].as_bool(), Some(false), "{text}");
    assert!(text.contains("# this satellite's own settings"), "{text}");
    assert!(text.contains("# where the primary listens"), "{text}");
    let loaded = Config::load(Some(config)).expect("the config still loads");
    assert_eq!(
        loaded
            .uplink
            .expect("[uplink]")
            .transport()
            .expect("usable"),
        UplinkTransport::Pinned(pin.to_string())
    );
}

/// A satellite record on `rig` (enrolled in the clear, admin `full`,
/// personal): `(device_id, token)`.
fn enrol(rig: &Rig) -> (String, String) {
    enrol_satellite_as(rig, HOST, Egress::Personal, SatelliteAdmin::Full, false)
}

/// The record `id` in `devices.json`.
fn record(rig: &Rig, id: &str) -> Value {
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap()).unwrap();
    file["devices"]
        .as_array()
        .expect("devices")
        .iter()
        .find(|d| d["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no record {id} in devices.json"))
}

fn host_summary(rig: &Rig) -> nostromo::ipc::devices::DeviceSummary {
    let (_, hosts) = rig.registry.summaries(|_| false);
    named(&hosts, HOST).clone()
}

fn connected(rig: &Rig) -> bool {
    rig.hub.router().is_connected(HOST)
}

fn jobs_frame(title: &str) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs: vec![serde_json::from_value(json!({
            "id": "0123456789abcdef", "state": "awaiting", "title": title, "repo": "/code/blog",
            "question": "q", "activity": "gate_hold",
        }))
        .unwrap()],
        host: None,
    }
}

/// A plaintext satellite-role uplink holding `token`, welcomed.
async fn plain_uplink(port: u16, token: &str) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let mut req = ws(port).into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("the plaintext uplink's upgrade");
    let hello = UplinkFrame::Client {
        msg: ClientMsg::Hello {
            capabilities: vec![],
            client_id: "holder".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            role: Some(HelloRole::Satellite {
                host: HOST.into(),
                egress: Egress::Personal,
            }),
        },
    };
    ws.send(Message::Text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    loop {
        match tokio::time::timeout(READ_TIMEOUT, ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) if t.contains("\"welcome\"") => return ws,
            Ok(Some(Ok(_))) => {}
            other => panic!("the plaintext uplink was not welcomed: {other:?}"),
        }
    }
}

/// Read until the peer closes: its close code, if it sent one.
async fn close_code_of(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    within: Duration,
) -> Option<u16> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, ws.next()).await {
            Ok(Some(Ok(Message::Close(f)))) => return f.map(|f| u16::from(f.code)),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_))) | Ok(None) => return None,
            Err(_) => panic!("not closed within {within:?}"),
        }
    }
}

/// Run `uplink secure`; the exit code and everything it said (its output and
/// any error text).
async fn run_secure(
    files: &Files,
    pin: &str,
    code: &str,
    url: &str,
    fail_after: Option<SecureStep>,
) -> (i32, String) {
    let mut out: Vec<u8> = Vec::new();
    let args = SecureArgs {
        pin,
        code,
        host_name: HOST,
        egress: Egress::Personal,
        url,
        token_path: &files.token,
        config_path: &files.config,
        fail_after,
    };
    let r = uplink_cli::secure(&args, &mut out).await;
    let mut text = String::from_utf8_lossy(&out).into_owned();
    let exit = match r {
        Ok(c) => c,
        Err(e) => {
            text.push_str(&format!("\n{e:#}"));
            EXIT_FAILED
        }
    };
    (exit, text)
}

/// Run `uplink pair`; the exit code and everything it said.
async fn run_pair(files: &Files, url: &str, pin: Option<&str>, code: &str) -> (i32, String) {
    let mut out: Vec<u8> = Vec::new();
    let args = PairArgs {
        url,
        pin,
        code,
        host_name: HOST,
        token_path: &files.token,
        config_path: &files.config,
    };
    let r = uplink_cli::pair_with(&args, &mut out).await;
    let mut text = String::from_utf8_lossy(&out).into_owned();
    let exit = match r {
        Ok(c) => c,
        Err(e) => {
            text.push_str(&format!("\n{e:#}"));
            EXIT_FAILED
        }
    };
    (exit, text)
}

/// A satellite enrolment code from the primary's own terminal (a secure
/// issuer).
async fn satellite_code(admin: &mut Conn) -> String {
    // A personal satellite, as `setup` and `config_text` say this one is (the
    // primary admits the uplink only for the record's host and egress).
    let rid = request_id();
    admin
        .send(&ClientMsg::DevicePairStart {
            request_id: rid.clone(),
            name_hint: None,
            satellite: Some(HOST.to_string()),
            admin: None,
            egress: Some(Egress::Personal),
            origin: None,
        })
        .await;
    match admin
        .next_matching(
            "the satellite code",
            move |m| matches!(m, ServerMsg::DevicePairing { request_id, .. } if *request_id == rid),
        )
        .await
    {
        ServerMsg::DevicePairing { code, .. } => code,
        _ => unreachable!(),
    }
}

/// Is a pairing code still open on `rig` (it was never presented)?
async fn code_still_good(rig: &Rig, id: &Identity, code: &str) {
    let files = Files::new();
    std::fs::write(&files.config, "").unwrap();
    let (exit, text) = run_pair(&files, &wss(rig.ws_port), Some(id.pin()), code).await;
    assert_eq!(exit, 0, "the code was used up or refused: {text}");
}

// ══ §1 config rules ═══════════════════════════════════════════════════════════

fn uplink(url: &str, pin: Option<&str>) -> UplinkConfig {
    UplinkConfig {
        url: url.to_string(),
        pin: pin.map(str::to_string),
        ..Default::default()
    }
}

/// Pins that are not `sha256/` and 43 base64url characters.
fn bad_pins() -> Vec<(&'static str, String)> {
    let (good, _) = vector();
    let b64 = pin_part(&good).to_string();
    vec![
        ("no prefix", b64.clone()),
        ("another hash", format!("sha1/{b64}")),
        ("42 characters", format!("sha256/{}", &b64[..42])),
        ("44 characters", format!("sha256/{b64}A")),
        ("padded", format!("sha256/{b64}=")),
        ("standard alphabet +", format!("sha256/+{}", &b64[1..])),
        ("standard alphabet /", format!("sha256//{}", &b64[1..])),
        ("empty", String::new()),
        ("prefix only", "sha256/".to_string()),
    ]
}

// Kills: a pinned uplink allowed on ws://; an unusable pin treated as no pin
// (a silent fall back to public roots or plaintext).
#[test]
fn the_transport_follows_the_scheme_and_the_pin() {
    let (good, _) = vector();
    assert_eq!(
        uplink("wss://10.0.0.5:47101", Some(&good))
            .transport()
            .unwrap(),
        UplinkTransport::Pinned(good.clone())
    );
    assert_eq!(
        uplink("wss://10.0.0.5:47101", Some(&format!("  {good}\n")))
            .transport()
            .unwrap(),
        UplinkTransport::Pinned(good.clone()),
        "a pin pasted with whitespace is trimmed"
    );
    assert_eq!(
        uplink("wss://10.0.0.5:47101", None).transport().unwrap(),
        UplinkTransport::PublicRoots
    );
    assert_eq!(
        uplink("ws://10.0.0.5:47101", None).transport().unwrap(),
        UplinkTransport::Plaintext
    );
    let err = uplink("ws://10.0.0.5:47101", Some(&good))
        .transport()
        .expect_err("ws:// with a pin is refused");
    assert!(format!("{err:#}").contains("must use wss://"), "{err:#}");
    for url in [
        "http://10.0.0.5:47101",
        "https://10.0.0.5:47101",
        "10.0.0.5:47101",
        "",
    ] {
        for pin in [None, Some(good.as_str())] {
            assert!(
                uplink(url, pin).transport().is_err(),
                "{url:?} with pin {pin:?} is refused"
            );
        }
    }
    for (what, bad) in bad_pins() {
        for url in ["wss://10.0.0.5:47101", "ws://10.0.0.5:47101"] {
            assert!(
                uplink(url, Some(&bad)).transport().is_err(),
                "{what} ({bad:?}) on {url} is refused, never read as no pin"
            );
        }
    }
}

#[test]
fn the_startup_warnings_say_what_each_transport_lacks() {
    let (good, _) = vector();
    assert_eq!(
        UplinkConfig::transport_warning(&UplinkTransport::Pinned(good)),
        None
    );
    let public = UplinkConfig::transport_warning(&UplinkTransport::PublicRoots).unwrap();
    assert!(
        public.contains("public certificate authorities"),
        "{public}"
    );
    let plain = UplinkConfig::transport_warning(&UplinkTransport::Plaintext).unwrap();
    assert!(plain.contains("nostromo uplink secure"), "{plain}");
}

/// `NOSTROMD_UPLINK_URL` is process-wide: only this test in this binary sets
/// it, under this lock, and puts it back.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVar(&'static str, Option<std::ffi::OsString>);

impl EnvVar {
    fn set(name: &'static str, value: &str) -> EnvVar {
        let was = std::env::var_os(name);
        std::env::set_var(name, value);
        EnvVar(name, was)
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.1.take() {
            Some(v) => std::env::set_var(self.0, v),
            None => std::env::remove_var(self.0),
        }
    }
}

// Kills: NOSTROMD_UPLINK_URL bypassing the rules (a pinned config sent over
// ws:// by an environment override).
#[test]
fn satellite_setup_applies_the_same_rules_to_the_url_nostromd_uplink_url_gives() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (good, _) = vector();
    let config = Config {
        host_name: Some(HOST.to_string()),
        uplink: Some(UplinkConfig {
            url: "wss://10.0.0.5:47101".into(),
            pin: Some(good.clone()),
            egress: Egress::Personal,
            ..Default::default()
        }),
        ..Default::default()
    };
    {
        let _env = EnvVar::set("NOSTROMD_UPLINK_URL", "ws://10.0.0.9:47101");
        let err = config
            .satellite_setup()
            .expect_err("the override to ws:// is refused for a pinned uplink");
        assert!(format!("{err:#}").contains("must use wss://"), "{err:#}");
    }
    {
        let _env = EnvVar::set("NOSTROMD_UPLINK_URL", "wss://10.0.0.9:47101");
        let s = config.satellite_setup().expect("wss:// with the pin");
        assert_eq!(s.uplink.url, "wss://10.0.0.9:47101");
        assert_eq!(
            s.uplink.transport().unwrap(),
            UplinkTransport::Pinned(good.clone())
        );
    }
    let _env = EnvVar::set("NOSTROMD_UPLINK_URL", "");
    let mut on_ws = config.clone();
    on_ws.uplink.as_mut().unwrap().url = "ws://10.0.0.5:47101".into();
    assert!(
        on_ws.satellite_setup().is_err(),
        "ws:// + pin in config.toml"
    );
    let mut bad = config.clone();
    bad.uplink.as_mut().unwrap().pin = Some("sha256/short".into());
    assert!(bad.satellite_setup().is_err(), "an unusable pin");
}

// ══ §2 the pin, the verifier, the client ══════════════════════════════════════

// Kills: a pin check that lets a near-miss through.
#[test]
fn parse_pin_accepts_sha256_and_43_base64url_characters_and_trims() {
    let (good, _) = vector();
    assert_eq!(tls::parse_pin(&good), Ok(good.clone()));
    assert_eq!(tls::parse_pin(&format!(" {good}\n")), Ok(good.clone()));
    // Every base64url class, and a canonical last character (a digest's 256
    // bits leave its low two bits zero).
    let all_url_safe = format!("sha256/{}A", "-_aZ09".repeat(7));
    assert_eq!(tls::parse_pin(&all_url_safe), Ok(all_url_safe.clone()));
}

#[test]
fn parse_pin_refuses_a_missing_prefix_a_wrong_length_padding_and_the_standard_alphabet() {
    let (good, _) = vector();
    let b64 = pin_part(&good).to_string();
    assert_eq!(tls::parse_pin(&b64), Err(PinError::Prefix));
    assert_eq!(
        tls::parse_pin(&format!("sha1/{b64}")),
        Err(PinError::Prefix)
    );
    assert_eq!(
        tls::parse_pin(&format!("sha256/{}", &b64[..42])),
        Err(PinError::Length)
    );
    assert_eq!(
        tls::parse_pin(&format!("sha256/{b64}A")),
        Err(PinError::Length)
    );
    assert_eq!(
        tls::parse_pin(&format!("sha256/{}=", &b64[..42])),
        Err(PinError::Alphabet),
        "padding in place of the last character"
    );
    assert_eq!(
        tls::parse_pin(&format!("sha256/+{}", &b64[1..])),
        Err(PinError::Alphabet)
    );
    assert_eq!(
        tls::parse_pin(&format!("sha256//{}", &b64[1..])),
        Err(PinError::Alphabet)
    );
    for (what, bad) in bad_pins() {
        assert!(tls::parse_pin(&bad).is_err(), "{what}: {bad:?}");
    }
    assert!(tls::PinnedVerifier::new("sha256/short").is_err());
}

// Kills: "pin compared to the certificate hash" (instead of the SPKI), and
// "names/dates checked (breaks reissue)".
#[test]
fn the_verifier_trusts_the_pinned_key_whatever_name_or_date_it_is_asked_about() {
    let key = new_key();
    let verifier = tls::PinnedVerifier::new(key.identity.pin()).unwrap();
    let cert = CertificateDer::from(key.identity.cert_der().to_vec());
    let far_future = UnixTime::since_unix_epoch(Duration::from_secs(4_102_444_800)); // 2100
    let epoch = UnixTime::since_unix_epoch(Duration::from_secs(1));
    for (name, now) in [
        ("nostromo", UnixTime::now()),
        ("evil.example", far_future),
        ("127.0.0.1", epoch),
    ] {
        let name = ServerName::try_from(name.to_string()).unwrap();
        assert!(
            verifier
                .verify_server_cert(&cert, &[], &name, &[], now)
                .is_ok(),
            "the pinned key is trusted for {name:?} at {now:?}"
        );
    }
    assert_eq!(verifier.mismatch(), None);
    // A certificate for the same key, another name, long expired.
    let odd = CertificateDer::from(odd_expired_cert(&key.key_pem));
    assert!(verifier
        .verify_server_cert(
            &odd,
            &[],
            &ServerName::try_from("127.0.0.1".to_string()).unwrap(),
            &[],
            UnixTime::now()
        )
        .is_ok());
}

// Kills: a verifier that hashes something other than the SPKI, or compares a
// prefix of it.
#[test]
fn the_verifier_refuses_a_certificate_whose_key_differs_by_one_byte_and_remembers_what_it_saw() {
    let key = new_key();
    let verifier = tls::PinnedVerifier::new(key.identity.pin()).unwrap();
    let mut der = key.identity.cert_der().to_vec();
    let spki = spki_in_cert(&der).expect("a P-256 SPKI");
    let at = der
        .windows(spki.len())
        .position(|w| w == spki.as_slice())
        .unwrap();
    let last = at + spki.len() - 1;
    der[last] ^= 0x01;
    let changed = spki_in_cert(&der).unwrap();
    let err = verifier
        .verify_server_cert(
            &CertificateDer::from(der),
            &[],
            &ServerName::try_from("127.0.0.1".to_string()).unwrap(),
            &[],
            UnixTime::now(),
        )
        .expect_err("one byte of the key differs");
    assert!(
        matches!(
            err,
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure
            )
        ),
        "{err:?}"
    );
    assert_eq!(verifier.mismatch(), Some(pin_of(&changed)));
}

#[tokio::test]
async fn the_pinned_client_speaks_tls_1_3_with_alpn_http_1_1_to_the_real_listener() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (stream, verifier) = pinned_handshake(rig.ws_port, id.pin()).await;
    let stream = stream.expect("a pinned handshake with the real listener");
    let (_, conn) = stream.get_ref();
    assert_eq!(
        conn.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    assert_eq!(conn.alpn_protocol(), Some(&b"http/1.1"[..]));
    assert_eq!(verifier.mismatch(), None);
}

#[tokio::test]
async fn the_pinned_client_refuses_a_server_that_offers_only_tls_1_2() {
    let key = new_key();
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS12])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(key.identity.cert_der().to_vec())],
        key_der(&key.key_pem),
    )
    .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let server = fake_primary(Some(TlsAcceptor::from(Arc::new(config))), Mode::Bare).await;
    let (stream, _) = pinned_handshake(server.port, key.identity.pin()).await;
    assert!(stream.is_err(), "a TLS 1.2 handshake was completed");
}

// Kills: "verifier skips the handshake signature" (verify_tls13_signature
// returning assertion() accepts anyone replaying the public certificate).
#[tokio::test]
async fn a_server_that_shows_the_pinned_certificate_but_signs_with_another_key_is_refused() {
    let real = new_key();
    let other = new_key();
    let acceptor = acceptor_presenting(
        real.identity.cert_der().to_vec(),
        signing_key(&other.key_pem),
    );
    let replay = fake_primary(Some(acceptor), Mode::Ws).await;
    let pin = real.identity.pin();

    let (stream, _) = pinned_handshake(replay.port, pin).await;
    assert!(
        stream.is_err(),
        "the pinned client finished a handshake signed by another key"
    );
    let transport = UplinkTransport::Pinned(pin.to_string());
    let failed =
        fail_of(tls::connect_uplink(&wss(replay.port), &transport, Some("tok-REPLAY")).await);
    assert!(
        failed.is_some(),
        "connect_uplink opened a WebSocket to a server that cannot sign as the pinned key"
    );
    assert_eq!(
        tls::probe(&wss(replay.port), Some(pin), READ_TIMEOUT).await,
        Probe::Unreachable,
        "a probe never says the key matches when the handshake signature is wrong"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        replay.upgrades().is_empty(),
        "an upgrade (and its token) reached the replaying server: {:?}",
        replay.bearers()
    );
    assert_eq!(replay.handshakes(), 0, "no handshake completed");
}

// Kills: "names/dates checked (breaks reissue)" at the connection level.
#[tokio::test]
async fn a_certificate_for_the_pinned_key_under_another_name_and_long_expired_still_connects() {
    let real = new_key();
    let acceptor = acceptor_presenting(odd_expired_cert(&real.key_pem), signing_key(&real.key_pem));
    let primary = fake_primary(Some(acceptor), Mode::Ws).await;
    let pin = real.identity.pin();
    let transport = UplinkTransport::Pinned(pin.to_string());
    match tls::connect_uplink(&wss(primary.port), &transport, Some("tok-ODD")).await {
        Ok(_) => {}
        Err(e) => panic!("the pinned key under an odd, expired certificate was refused: {e:?}"),
    }
    wait_for("the upgrade", READ_TIMEOUT, || {
        !primary.upgrades().is_empty()
    })
    .await;
    assert_eq!(primary.bearers()[0].as_deref(), Some("tok-ODD"));
    assert_eq!(
        tls::probe(&wss(primary.port), Some(pin), READ_TIMEOUT).await,
        Probe::KeyMatches
    );
}

// Kills: "KeyChanged reported as unreachable"; a token sent to a server that
// failed the pin.
#[tokio::test]
async fn connect_uplink_to_another_key_is_key_changed_with_its_fingerprint_and_sends_nothing() {
    let real = new_key();
    let impostor = new_key();
    let server = fake_primary(Some(acceptor_of(&impostor.identity)), Mode::Ws).await;
    let transport = UplinkTransport::Pinned(real.identity.pin().to_string());
    match fail_of(tls::connect_uplink(&wss(server.port), &transport, Some("tok-IMPOSTOR")).await) {
        Some(ConnectFail::KeyChanged { seen_fingerprint }) => {
            assert!(is_fingerprint(&seen_fingerprint), "{seen_fingerprint}");
            assert_eq!(
                seen_fingerprint,
                fingerprint_of(impostor.identity.spki_der()),
                "the fingerprint of the key the server presented"
            );
        }
        other => panic!("expected KeyChanged, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(server.upgrades().is_empty(), "{:?}", server.bearers());
    assert_eq!(server.handshakes(), 0);
}

// Kills: "token header sent before the scheme check"; a dial on a scheme the
// transport does not allow.
#[tokio::test]
async fn connect_uplink_checks_the_scheme_before_dialling() {
    let spy = fake_primary(None, Mode::Bare).await;
    let (pin, _) = vector();
    for (url, transport) in [
        (ws(spy.port), UplinkTransport::Pinned(pin.clone())),
        (ws(spy.port), UplinkTransport::PublicRoots),
        (wss(spy.port), UplinkTransport::Plaintext),
    ] {
        assert_eq!(
            fail_of(tls::connect_uplink(&url, &transport, Some("tok-SCHEME")).await),
            Some(ConnectFail::WrongScheme),
            "{url} with {transport:?}"
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(spy.accepts(), 0, "a wrong scheme was dialled");
}

/// A plaintext server that reads one request head and answers `answer`.
async fn http_answerer(answer: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !contains_bytes(&head, b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = s.write_all(&answer).await;
                let _ = s.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn connect_uplink_reads_426_tls_required_as_a_secure_link_being_needed() {
    let fixture = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tls/http-426-tls-required.txt"),
    )
    .unwrap();
    let port = http_answerer(fixture.clone()).await;
    assert_eq!(
        fail_of(tls::connect_uplink(&ws(port), &UplinkTransport::Plaintext, Some("tok")).await),
        Some(ConnectFail::SecureLinkNeeded)
    );
    // A 426 that does not say why is not this.
    let text = String::from_utf8(fixture).unwrap();
    let unlabelled = text.replace("X-Nostromo-Refused: tls_required\r\n", "");
    let port = http_answerer(unlabelled.into_bytes()).await;
    assert!(
        matches!(
            fail_of(tls::connect_uplink(&ws(port), &UplinkTransport::Plaintext, Some("tok")).await),
            Some(ConnectFail::Unreachable(_))
        ),
        "a 426 without X-Nostromo-Refused: tls_required"
    );
    // The real listener under require_tls.
    let rig = Rig::new().await;
    let _id = secure(&rig);
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    let (_, token) = enrol(&rig);
    assert_eq!(
        fail_of(
            tls::connect_uplink(&ws(rig.ws_port), &UplinkTransport::Plaintext, Some(&token)).await
        ),
        Some(ConnectFail::SecureLinkNeeded)
    );
}

// Kills: "silent close reported as key changed".
#[tokio::test]
async fn a_tls_hello_to_a_primary_without_tls_is_unreachable_never_key_changed() {
    let rig = Rig::new().await;
    let (_, token) = enrol(&rig);
    let (pin, _) = vector();
    match fail_of(
        tls::connect_uplink(
            &wss(rig.ws_port),
            &UplinkTransport::Pinned(pin.clone()),
            Some(&token),
        )
        .await,
    ) {
        Some(ConnectFail::Unreachable(why)) => {
            assert!(!why.contains(&token), "the reason names the token: {why}")
        }
        other => panic!("expected Unreachable, got {other:?}"),
    }
    assert_eq!(
        tls::probe(&wss(rig.ws_port), Some(&pin), READ_TIMEOUT).await,
        Probe::Unreachable
    );
    assert_eq!(
        host_summary(&rig).last_seen_at,
        None,
        "nothing was admitted"
    );
}

#[tokio::test]
async fn without_a_pin_a_self_signed_primary_is_refused_by_public_roots() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    let (_, token) = enrol(&rig);
    assert!(
        matches!(
            fail_of(
                tls::connect_uplink(
                    &wss(rig.ws_port),
                    &UplinkTransport::PublicRoots,
                    Some(&token)
                )
                .await
            ),
            Some(ConnectFail::Unreachable(_))
        ),
        "a self-signed key is not a public CA's"
    );
    assert_eq!(host_summary(&rig).last_seen_at, None);
}

// Kills: "status probe sends the token" (the probe sends nothing after the
// handshake); KeyChanged reported as unreachable by the probe.
#[tokio::test]
async fn probe_finds_the_key_matching_changed_unreachable_plaintext_or_not_pinned_and_sends_nothing(
) {
    let key = new_key();
    let other = new_key();
    let bare = fake_primary(Some(acceptor_of(&key.identity)), Mode::Bare).await;
    let pin = key.identity.pin();
    assert_eq!(
        tls::probe(&wss(bare.port), Some(pin), READ_TIMEOUT).await,
        Probe::KeyMatches
    );
    assert_eq!(
        tls::probe(&wss(bare.port), Some(other.identity.pin()), READ_TIMEOUT).await,
        Probe::KeyChanged {
            fingerprint: fingerprint_of(key.identity.spki_der())
        }
    );
    assert_eq!(
        tls::probe(&wss(dead_port()), Some(pin), Duration::from_secs(2)).await,
        Probe::Unreachable
    );
    let spy = fake_primary(None, Mode::Bare).await;
    assert_eq!(
        tls::probe(&ws(spy.port), None, READ_TIMEOUT).await,
        Probe::Plaintext
    );
    assert_eq!(
        tls::probe(&wss(bare.port), None, READ_TIMEOUT).await,
        Probe::NotPinned
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        bare.app_bytes(),
        0,
        "the probe sent something after the handshake"
    );
    assert_eq!(spy.accepts(), 0, "a ws:// url is not probed");
}

// The hand-built servers do what the tests above assume, checked with the
// support client (`tls_rig`: it verifies the handshake signature with the ring
// provider and ignores names and dates), so a correct client cannot fail on
// the harness. Green on the skeleton by design.
#[tokio::test]
async fn harness_the_hand_built_tls_servers_behave_as_the_tests_assume() {
    let real = new_key();
    let other = new_key();
    let pin = real.identity.pin();

    // The scripted primary over TLS: an upgrade's bearer is recorded and an
    // uplink hello is welcomed.
    let fake = fake_primary(Some(acceptor_of(&real.identity)), Mode::Ws).await;
    let stream = tls_stream_with(fake.port, client_config(pin), "127.0.0.1")
        .await
        .expect("a pinned handshake with the scripted primary");
    let mut req = wss(fake.port).into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", HeaderValue::from_static("Bearer tok-H"));
    let (mut ws, _) = tokio_tungstenite::client_async(req, MaybeTlsStream::Rustls(stream))
        .await
        .expect("the upgrade");
    let hello = UplinkFrame::Client {
        msg: ClientMsg::Hello {
            capabilities: vec![],
            client_id: "harness".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            role: Some(HelloRole::Satellite {
                host: HOST.into(),
                egress: Egress::Personal,
            }),
        },
    };
    ws.send(Message::Text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    match tokio::time::timeout(READ_TIMEOUT, ws.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => {
            let v: Value = serde_json::from_str(&t).unwrap();
            assert_eq!(v["uplink"], "server", "{v}");
            assert_eq!(v["msg"]["type"], "welcome", "{v}");
        }
        other => panic!("no welcome: {other:?}"),
    }
    assert_eq!(fake.bearers(), vec![Some("tok-H".to_string())]);
    assert_eq!(fake.handshakes(), 1);

    // The odd, expired certificate for the right key passes a pin check.
    let odd = fake_primary(
        Some(acceptor_presenting(
            odd_expired_cert(&real.key_pem),
            signing_key(&real.key_pem),
        )),
        Mode::Bare,
    )
    .await;
    assert!(tls_stream_with(odd.port, client_config(pin), "127.0.0.1")
        .await
        .is_ok());

    // The pinned certificate signed with another key fails on the signature
    // alone: with the matching key the same certificate passes.
    let replay = fake_primary(
        Some(acceptor_presenting(
            real.identity.cert_der().to_vec(),
            signing_key(&other.key_pem),
        )),
        Mode::Bare,
    )
    .await;
    assert!(
        tls_stream_with(replay.port, client_config(pin), "127.0.0.1")
            .await
            .is_err()
    );
    let honest = fake_primary(
        Some(acceptor_presenting(
            real.identity.cert_der().to_vec(),
            signing_key(&real.key_pem),
        )),
        Mode::Bare,
    )
    .await;
    assert!(
        tls_stream_with(honest.port, client_config(pin), "127.0.0.1")
            .await
            .is_ok()
    );

    // The proxy forwards, counts and cuts.
    let rig = Rig::new().await;
    let proxy = proxy_to(rig.ws_port).await;
    let mut conn = Conn::ws(proxy.port, None).await;
    conn.send(&Conn::hello(&[], false)).await;
    conn.next_matching("a Welcome through the proxy", |m| {
        matches!(m, ServerMsg::Welcome { .. })
    })
    .await;
    assert_eq!(proxy.count(), 1);
    assert!(contains_bytes(&proxy.client_bytes()[0], b"GET /"));
    proxy.kill_all();
    conn.expect_close_within(READ_TIMEOUT).await;
}

// ══ 1. a pinned uplink works ══════════════════════════════════════════════════

#[tokio::test]
async fn a_pinned_satellite_is_admitted_over_wss_and_carries_publish_device_verbs_and_a_routed_attach(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let _phone = rig.mint_device("Phone");
    let (_, token) = enrol(&rig);
    let files = Files::with(&token, &wss(rig.ws_port));
    let sat = start_sat(&wss(rig.ws_port), Some(id.pin()), &files.token);
    wait_for("the pinned uplink to be admitted", LONG, || connected(&rig)).await;
    assert_eq!(
        host_summary(&rig).last_transport,
        Some(LastTransport::Tls),
        "the satellite came in over TLS"
    );

    // The local Mac is told how its link is secured, with its own pin.
    let mut mac = follower(&sat).await;
    let state = wait_security(&mut mac, "pinned", LONG).await;
    assert_eq!(state["host"], HOST, "{state}");
    assert_eq!(
        state["server_fingerprint"],
        fingerprint_of(id.spki_der()),
        "{state}"
    );
    assert!(state.get("seen_fingerprint").is_none(), "{state}");

    // Publish: the satellite's broadcast reaches the primary's subscribers.
    let mut watcher = rig.unix(vec![Topic::MotherJobs], false).await;
    sat.server.broadcast(jobs_frame("PINNED-title"));
    match watcher
        .next_matching("the satellite's jobs", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await
    {
        ServerMsg::MotherJobs { jobs, host } => {
            assert_eq!(host.as_deref(), Some(HOST));
            assert_eq!(jobs[0].title, "PINNED-title");
        }
        _ => unreachable!(),
    }

    // A device verb from the local Mac runs on the primary and is answered.
    let rid = request_id();
    mac.send(&ClientMsg::DeviceList {
        request_id: rid.clone(),
    })
    .await;
    match mac
        .next_matching("the device list from the primary", |m| {
            matches!(m, ServerMsg::Devices { .. })
        })
        .await
    {
        ServerMsg::Devices { devices, .. } => {
            assert!(devices.iter().any(|d| d.name == "Phone"), "{devices:?}")
        }
        _ => unreachable!(),
    }

    // A routed attach from the primary reaches the satellite's session.
    {
        let mut mgr = sat.session_mgr.lock().unwrap();
        mgr.set_focus_registry(vec![serde_json::from_value(json!({
            "tag": "cody-x", "display_name": "x", "agent_name": "cody", "is_built_in": false,
            "project_path": "/code/blog",
        }))
        .unwrap()]);
        mgr.spawn_program_for_test("cody-x", "/bin/sleep".into(), vec!["30".into()])
            .expect("a stand-in session");
    }
    let mut asker = rig.unix(vec![], false).await;
    asker
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    asker
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    asker
        .send(&ClientMsg::SessionAttach {
            tag: "cody-x".into(),
            host: Some(HOST.into()),
            approval_cards: false,
        })
        .await;
    wait_for("the routed attach on the satellite", LONG, || {
        sat.session_mgr
            .lock()
            .unwrap()
            .network_client_ids_for_test()
            .iter()
            .any(|k| k.starts_with("uplink:"))
    })
    .await;
}

// ══ 2. another key ════════════════════════════════════════════════════════════

// Kills: "KeyChanged reported as unreachable"; "falls back to ws:// on TLS
// failure"; a key_changed state that is not sticky; a token sent to the wrong
// key.
#[tokio::test]
async fn another_key_is_key_changed_sees_no_request_backs_off_and_heals_when_the_right_key_returns()
{
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (_, token) = enrol(&rig);
    let impostor = new_key();
    let fake = fake_primary(Some(acceptor_of(&impostor.identity)), Mode::Ws).await;
    let proxy = proxy_to(fake.port).await;
    let files = Files::with(&token, &wss(proxy.port));
    let sat = start_sat(&wss(proxy.port), Some(id.pin()), &files.token);
    let mut mac = follower(&sat).await;

    let state = wait_security(&mut mac, "key_changed", LONG).await;
    assert_eq!(
        state["seen_fingerprint"],
        fingerprint_of(impostor.identity.spki_der()),
        "{state}"
    );
    assert_eq!(state["host"], HOST, "{state}");

    // It tries again, with the backoff (1 s, then 2 s), not in a tight loop.
    wait_for("a second attempt at the impostor", LONG, || {
        fake.accepts() >= 2
    })
    .await;
    let t = fake.accept_times();
    assert!(
        t[1] - t[0] >= Duration::from_millis(900),
        "retried after {:?}",
        t[1] - t[0]
    );
    assert!(
        fake.upgrades().is_empty(),
        "a request reached the other key"
    );
    assert_eq!(
        fake.handshakes(),
        0,
        "the handshake with the other key finished"
    );
    for bytes in proxy.client_bytes() {
        assert!(
            !contains_bytes(&bytes, token.as_bytes()),
            "the token crossed"
        );
        assert!(
            !contains_bytes(&bytes, b"GET /"),
            "a plaintext request was sent (a fall back to ws://)"
        );
    }

    // Unreachable meanwhile: still key_changed (sticky until a pinned handshake).
    proxy.set_target(dead_port());
    let n = proxy.count();
    wait_for("an attempt while unreachable", LONG, || proxy.count() > n).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    mac.sync().await;
    let last = latest_security(&mac).unwrap();
    assert_eq!(last["uplink_security"], "key_changed", "{last}");

    // The right key returns: admitted, and the Mac is told pinned.
    proxy.set_target(rig.ws_port);
    wait_for("the link to heal", LONG, || connected(&rig)).await;
    wait_security(&mut mac, "pinned", LONG).await;
    let states: Vec<String> = security_states(&mac)
        .iter()
        .map(|v| v["uplink_security"].as_str().unwrap_or("").to_string())
        .collect();
    let first_changed = states.iter().position(|s| s == "key_changed").unwrap();
    let healed = states.iter().rposition(|s| s == "pinned").unwrap();
    assert!(
        states[first_changed..healed]
            .iter()
            .all(|s| s == "key_changed"),
        "key_changed was not sticky until the pinned handshake: {states:?}"
    );
}

// ══ 4. what never dials ═══════════════════════════════════════════════════════

// Kills: "secured token sent on ws://" (a pinned config dialled over ws://).
#[tokio::test]
async fn a_pinned_config_on_ws_never_dials_and_the_daemon_logs_why() {
    install_log_capture();
    let spy = fake_primary(None, Mode::Ws).await;
    let (pin, _) = vector();
    let files = Files::with("tok-WS-PIN", &ws(spy.port));
    let _sat = start_sat(&ws(spy.port), Some(&pin), &files.token);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(spy.accepts(), 0, "a pinned uplink dialled ws://");
    let logs = captured_logs();
    assert!(
        logs.lines()
            .any(|l| l.contains("ERROR") && l.contains("wss://")),
        "no error says the pinned uplink must use wss://"
    );
}

#[tokio::test]
async fn an_unusable_pin_never_dials() {
    let spy = fake_primary(None, Mode::Bare).await;
    let files = Files::with("tok-BAD-PIN", &wss(spy.port));
    let _sat = start_sat(&wss(spy.port), Some("sha256/not-a-pin"), &files.token);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        spy.accepts(),
        0,
        "an unusable pin was dialled (as unpinned?)"
    );
}

#[tokio::test]
async fn without_a_pin_the_daemon_checks_public_roots_so_a_self_signed_primary_never_admits_it() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    let (_, token) = enrol(&rig);
    let files = Files::with(&token, &wss(rig.ws_port));
    let sat = start_sat(&wss(rig.ws_port), None, &files.token);
    let mut mac = follower(&sat).await;
    let state = wait_security(&mut mac, "public_roots", LONG).await;
    assert!(state.get("server_fingerprint").is_none(), "{state}");
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert!(!connected(&rig));
    assert_eq!(host_summary(&rig).last_seen_at, None);
}

// ══ 5. uplink pair --pin ══════════════════════════════════════════════════════

#[tokio::test]
async fn pair_over_pinned_tls_stores_the_token_the_marker_and_the_url_and_pin_and_is_secured() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::new();
    std::fs::write(&files.config, config_text("ws://old:1", &files.token)).unwrap();
    let url = wss(rig.ws_port);
    let (exit, text) = run_pair(&files, &url, Some(id.pin()), &code).await;
    assert_eq!(exit, 0, "{text}");

    let token = files.token_now().expect("the token");
    assert!(!token.is_empty());
    assert_eq!(mode_of(&files.token), 0o600);
    assert!(!text.contains(&token), "the token was printed");
    assert!(!contains_digit_run(&text, &code), "the code was printed");
    assert!(files.marker().exists(), "the secured marker");
    assert_eq!(
        std::fs::read(files.marker()).unwrap(),
        b"",
        "an empty marker"
    );
    assert_eq!(mode_of(&files.marker()), 0o600);
    assert_config_pinned(&files.config, &url, id.pin());

    // The primary minted it over TLS.
    assert!(
        host_summary(&rig).token_secured,
        "the token is token_secured"
    );
    let sat = UplinkSat::connect(&rig, Some(id.pin()), HOST, Egress::Personal, &token).await;
    sat.close().await;
}

#[tokio::test]
async fn pair_with_wss_but_no_pin_is_refused_writes_nothing_and_the_code_stays_good() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::new();
    std::fs::write(&files.config, config_text("ws://old:1", &files.token)).unwrap();
    let before = files.snapshot();
    let (exit, text) = run_pair(&files, &wss(rig.ws_port), None, &code).await;
    assert_eq!(exit, EXIT_FAILED, "{text}");
    assert!(text.contains("add --pin"), "{text}");
    assert_eq!(files.snapshot(), before, "something was written");
    code_still_good(&rig, &id, &code).await;
}

// Kills: a token written (or a Pair sent) before the pin was checked.
#[tokio::test]
async fn pair_with_the_wrong_pin_writes_nothing_and_the_primary_never_sees_the_pair() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::new();
    std::fs::write(&files.config, config_text("ws://old:1", &files.token)).unwrap();
    let before = files.snapshot();
    let (wrong, _) = vector();
    let (exit, text) = run_pair(&files, &wss(rig.ws_port), Some(&wrong), &code).await;
    assert_eq!(exit, EXIT_FAILED, "{text}");
    assert_eq!(files.snapshot(), before, "something was written");
    code_still_good(&rig, &id, &code).await;
}

#[tokio::test]
async fn pair_over_ws_enrols_as_before_with_a_warning_and_no_marker_or_config_change() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::new();
    std::fs::write(&files.config, config_text("ws://old:1", &files.token)).unwrap();
    let config_before = files.config_now();
    let (exit, text) = run_pair(&files, &ws(rig.ws_port), None, &code).await;
    assert_eq!(exit, 0, "{text}");
    assert!(files.token_now().is_some_and(|t| !t.is_empty()));
    assert!(!files.marker().exists(), "a ws:// token is not secured");
    assert_eq!(files.config_now(), config_before);
    assert!(text.contains(&format!("Enrolled {HOST} with")), "{text}");
    assert!(
        text.lines().any(|l| !l.starts_with("Enrolled")
            && (l.contains("secure") || l.contains("encrypt") || l.contains("wss://"))),
        "no warning that the link is not encrypted: {text}"
    );
}

// ══ 6. uplink secure ══════════════════════════════════════════════════════════

/// A secured rig with an enrolled satellite: `(rig, identity, device id, token)`.
async fn primary_with_satellite() -> (Rig, Identity, String, String) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (sat_id, token) = enrol(&rig);
    (rig, id, sat_id, token)
}

#[tokio::test]
async fn uplink_secure_replaces_the_token_over_tls_keeps_the_old_one_as_previous_and_pins_the_config(
) {
    let (rig, id, sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, 0, "{text}");

    assert_eq!(files.previous_now().as_deref(), Some(t0.as_str()));
    assert_eq!(mode_of(&files.previous()), 0o600);
    assert!(files.marker().exists());
    assert_eq!(std::fs::read(files.marker()).unwrap(), b"");
    assert_eq!(mode_of(&files.marker()), 0o600);
    let t1 = files.token_now().unwrap();
    assert_ne!(t1, t0, "the token was replaced");
    assert_eq!(mode_of(&files.token), 0o600);
    assert_eq!(
        record(&rig, &sat_id)["pending_token_hash"],
        json!(token_hash(&t1)),
        "the new token is the one the primary issued"
    );
    assert_config_pinned(&files.config, &wss(rig.ws_port), id.pin());

    let fp = fingerprint_of(id.spki_der());
    assert!(text.contains(&format!("key {fp}")), "{text}");
    assert!(
        text.contains("Token replaced; it becomes the only one when nostromd restarts"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.contains("launchctl kickstart -k") && l.contains("dev.nostromo.nostromd")),
        "{text}"
    );
    assert!(
        !text.contains(&t0) && !text.contains(&t1),
        "a token was printed"
    );
    assert!(!contains_digit_run(&text, &code), "the code was printed");

    // The old token still works until the new one is used.
    let sat = UplinkSat::connect(&rig, Some(id.pin()), HOST, Egress::Personal, &t0).await;
    sat.close().await;
}

#[tokio::test]
async fn after_secure_the_restarted_daemon_uses_the_new_token_over_wss_and_the_old_one_dies_with_4002(
) {
    let (rig, id, _sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, 0, "{text}");
    let t1 = files.token_now().unwrap();

    // Someone still holding the old token over plaintext.
    let mut holder = plain_uplink(rig.ws_port, &t0).await;
    // The restarted daemon, with the config `uplink secure` wrote.
    let sat = start_sat(&wss(rig.ws_port), Some(id.pin()), &files.token);
    assert_eq!(
        close_code_of(&mut holder, LONG).await,
        Some(CLOSE_TOKEN_REPLACED),
        "the old token's plaintext uplink is closed 4002"
    );
    wait_for("the new token to be admitted", LONG, || connected(&rig)).await;
    wait_for("the previous token to be deleted", LONG, || {
        !files.previous().exists()
    })
    .await;
    assert_eq!(files.token_now().as_deref(), Some(t1.as_str()));
    assert!(
        files.marker().exists(),
        "the marker stays with the secured token"
    );
    assert_eq!(
        plain_token_outcome(rig.ws_port, &t0).await,
        Err("unknown".to_string()),
        "the old token is dead"
    );
    assert!(host_summary(&rig).token_secured);
    let mut mac = follower(&sat).await;
    wait_security(&mut mac, "pinned", LONG).await;
}

// Kills: "rotate sent without a code" (from the CLI).
#[tokio::test]
async fn uplink_secure_without_a_code_is_a_usage_error_naming_the_command_and_sends_nothing() {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let files = Files::with("tok-NOCODE", &ws(fake.port));
    let before = files.snapshot();
    let (exit, text) = run_secure(&files, key.identity.pin(), "", &ws(fake.port), None).await;
    assert_eq!(exit, EXIT_USAGE, "{text}");
    assert!(
        text.contains(&format!("nostromo device pair --satellite {HOST}")),
        "{text}"
    );
    assert_eq!(files.snapshot(), before);
    fake.assert_no_rotate();
}

#[tokio::test]
async fn uplink_secure_with_a_wrong_code_or_another_hosts_code_is_refused_in_words_and_changes_nothing(
) {
    let (rig, id, _sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let real = satellite_code(&mut admin).await;
    let for_mars = pair_start_keyed(&mut admin, Some("mars")).await.code;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let before = files.snapshot();
    let words = format!(
        "That code is wrong or was not made for {HOST}. Run `nostromo device pair --satellite {HOST}` on the primary for a new one."
    );
    for code in [wrong_code(&real), for_mars] {
        let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
        assert_eq!(exit, EXIT_FAILED, "{text}");
        assert!(text.contains(&words), "{text}");
        assert!(!text.contains(&t0), "the token was printed");
        assert!(!contains_digit_run(&text, &code), "the code was printed");
        assert_eq!(files.snapshot(), before, "a refusal changed the disk");
    }
}

#[tokio::test]
async fn uplink_secure_puts_every_refusal_the_primary_can_send_into_words_and_changes_nothing() {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/tls/rotate-refusal-reasons.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let reasons: Vec<String> = fixture["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect();
    assert!(reasons.len() >= 9, "{reasons:?}");
    let files = Files::with("tok-REFUSED", &ws(fake.port));
    let before = files.snapshot();
    for reason in &reasons {
        fake.refuse_rotation_with(reason);
        let (exit, text) =
            run_secure(&files, key.identity.pin(), "482913", &ws(fake.port), None).await;
        assert_eq!(exit, EXIT_FAILED, "{reason}: {text}");
        assert_eq!(files.snapshot(), before, "{reason} changed the disk");
        assert!(
            text.lines().any(|l| l.trim() != reason.as_str()
                && l.split_whitespace().count() >= 4
                && !l.contains('{')),
            "{reason} is not put into words: {text}"
        );
        assert!(!text.contains("tok-REFUSED"), "the token was printed");
        assert!(!contains_digit_run(&text, "482913"), "the code was printed");
        match reason.as_str() {
            "code_invalid" => assert!(
                text.contains(&format!(
                    "That code is wrong or was not made for {HOST}. Run `nostromo device pair --satellite {HOST}` on the primary for a new one."
                )),
                "{text}"
            ),
            "rate_limited" => {
                assert!(text.contains("hour"), "{text}");
                assert!(text.contains("pair"), "{text}");
            }
            _ => {}
        }
    }
}

// Kills: a token or config written before the pin was checked.
#[tokio::test]
async fn uplink_secure_with_the_wrong_pin_names_the_key_the_primary_showed_and_writes_nothing() {
    let (rig, id, _sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let before = files.snapshot();
    let (wrong, _) = vector();
    let (exit, text) = run_secure(&files, &wrong, &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, EXIT_FAILED, "{text}");
    assert!(
        text.contains(&format!(
            "The primary's key is {}, not the one you gave",
            fingerprint_of(id.spki_der())
        )),
        "{text}"
    );
    assert!(text.contains("nostromo tls show"), "{text}");
    assert_eq!(files.snapshot(), before);
    // The rotation never reached the primary: the code is still good.
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, 0, "{text}");
}

/// `uplink secure` stopped after `step`; then run again with a new code. What
/// each stop leaves on disk shows the order of the writes.
async fn secure_interrupted_after(step: SecureStep) {
    let (rig, id, sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let config_before = files.config_now();
    let code = satellite_code(&mut admin).await;
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), Some(step)).await;
    assert_ne!(exit, 0, "a stop after {step:?} is a failure: {text}");
    assert_eq!(
        files.previous_now().as_deref(),
        Some(t0.as_str()),
        "the old token is saved first"
    );
    match step {
        SecureStep::Previous => {
            assert!(!files.marker().exists(), "the marker comes after previous");
            assert_eq!(files.token_now().as_deref(), Some(t0.as_str()));
        }
        SecureStep::Marker => {
            assert!(files.marker().exists());
            assert_eq!(
                files.token_now().as_deref(),
                Some(t0.as_str()),
                "the marker is written before the new token"
            );
        }
        SecureStep::Token => {
            assert!(files.marker().exists());
            let t1 = files.token_now().unwrap();
            assert_ne!(t1, t0);
            assert_eq!(
                record(&rig, &sat_id)["pending_token_hash"],
                json!(token_hash(&t1))
            );
        }
    }
    assert_eq!(
        files.config_now(),
        config_before,
        "the config is rewritten last"
    );

    // Again, with a new code: one consistent set.
    let code = satellite_code(&mut admin).await;
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, 0, "the re-run after a stop at {step:?}: {text}");
    let latest = files.token_now().unwrap();
    assert_ne!(latest, t0);
    assert_eq!(
        record(&rig, &sat_id)["pending_token_hash"],
        json!(token_hash(&latest)),
        "the token on disk is the latest the primary issued"
    );
    let previous = files.previous_now().expect("a previous token");
    assert_ne!(previous, latest);
    assert!(files.marker().exists());
    assert_config_pinned(&files.config, &wss(rig.ws_port), id.pin());
    // The token on disk is admitted over TLS.
    let sat = UplinkSat::connect(&rig, Some(id.pin()), HOST, Egress::Personal, &latest).await;
    sat.close().await;
}

// Kills: "token file replaced before the new token is in hand" (a stop after
// previous leaves the token unchanged).
#[tokio::test]
async fn uplink_secure_stopped_after_saving_previous_leaves_the_token_and_config_alone_and_a_rerun_finishes(
) {
    secure_interrupted_after(SecureStep::Previous).await;
}

// Kills: "marker written after the new token".
#[tokio::test]
async fn uplink_secure_stopped_after_the_marker_still_has_the_old_token_and_a_rerun_finishes() {
    secure_interrupted_after(SecureStep::Marker).await;
}

#[tokio::test]
async fn uplink_secure_stopped_after_the_new_token_has_not_touched_the_config_and_a_rerun_finishes()
{
    secure_interrupted_after(SecureStep::Token).await;
}

// ══ 7. the daemon after uplink secure ═════════════════════════════════════════

// Kills: "secured token sent on ws://".
#[tokio::test]
async fn after_secure_the_running_plaintext_daemon_never_redials_ws_and_says_restart_needed() {
    let (rig, id, _sat_id, t0) = primary_with_satellite().await;
    let proxy = proxy_to(rig.ws_port).await;
    let files = Files::with(&t0, &ws(proxy.port));
    let sat = start_sat(&ws(proxy.port), None, &files.token);
    wait_for("the plaintext uplink", LONG, || connected(&rig)).await;
    let mut mac = follower(&sat).await;
    wait_security(&mut mac, "plaintext", LONG).await;

    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let (exit, text) = run_secure(&files, id.pin(), &code, &ws(proxy.port), None).await;
    assert_eq!(exit, 0, "{text}");
    let t1 = files.token_now().unwrap();

    // The running daemon's link drops.
    let n = proxy.count();
    proxy.kill_all();
    wait_security(&mut mac, "restart_needed", LONG).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(
        proxy.count(),
        n,
        "the daemon dialled again over ws:// with a secured token on disk"
    );
    for bytes in proxy.client_bytes() {
        assert!(
            !contains_bytes(&bytes, format!("Bearer {t1}").as_bytes()),
            "the secured token crossed in the clear"
        );
    }
    assert_eq!(
        files.token_now().as_deref(),
        Some(t1.as_str()),
        "nothing deleted"
    );
    assert!(files.previous().exists() && files.marker().exists());
}

// Kills: a dropped rotation the daemon cannot recover from; the previous token
// presented over ws://.
#[tokio::test]
async fn a_new_token_the_primary_dropped_after_a_day_falls_back_once_to_the_previous_over_wss() {
    let (rig, id, sat_id, t0) = primary_with_satellite().await;
    let t1 = rig
        .registry
        .rotate_token_at(&sat_id, Utc::now() - chrono::Duration::hours(25))
        .expect("a rotation a day old");
    let files = Files::with(&t1, &wss(rig.ws_port));
    files.as_secure_left_them(&t1, &t0);
    let sat = start_sat(&wss(rig.ws_port), Some(id.pin()), &files.token);
    wait_for("the previous token to be admitted", LONG, || {
        connected(&rig)
    })
    .await;
    assert_eq!(host_summary(&rig).last_transport, Some(LastTransport::Tls));
    wait_for("the previous token to move back", LONG, || {
        files.token_now().as_deref() == Some(t0.as_str())
    })
    .await;
    assert!(
        !files.previous().exists(),
        "previous moved back to the token"
    );
    assert!(
        !files.marker().exists(),
        "the token is not secured any more"
    );
    let mut mac = follower(&sat).await;
    let state = wait_security(&mut mac, "rotation_incomplete", LONG).await;
    assert_eq!(state["host"], HOST);
}

#[tokio::test]
async fn a_refused_new_token_falls_back_to_the_previous_exactly_once_and_over_wss() {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    fake.refuse(&["tok-NEW"]);
    let files = Files::with("tok-NEW", &wss(fake.port));
    files.as_secure_left_them("tok-NEW", "tok-OLD");
    let _sat = start_sat(&wss(fake.port), Some(key.identity.pin()), &files.token);
    wait_for("two upgrades", LONG, || fake.upgrades().len() >= 2).await;
    let bearers = fake.bearers();
    assert_eq!(
        &bearers[..2],
        &[Some("tok-NEW".to_string()), Some("tok-OLD".to_string())],
        "the new token first, then the previous one"
    );
    assert_eq!(
        fake.handshakes(),
        fake.upgrades().len(),
        "every upgrade was over TLS"
    );
    fake.wait_frame("the satellite's subscribe", |f| {
        frame_type_is(f, "subscribe")
    })
    .await;
    wait_for("the previous token to move back", LONG, || {
        files.token_now().as_deref() == Some("tok-OLD")
    })
    .await;
    assert!(!files.previous().exists());
    assert!(!files.marker().exists());
    fake.assert_no_rotate();
}

// Kills: "previous token presented after the new one worked".
#[tokio::test]
async fn the_previous_token_is_never_presented_once_the_new_one_has_worked() {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let files = Files::with("tok-NEW", &wss(fake.port));
    files.as_secure_left_them("tok-NEW", "tok-OLD");
    let _sat = start_sat(&wss(fake.port), Some(key.identity.pin()), &files.token);
    fake.wait_frame("the satellite's subscribe", |f| {
        frame_type_is(f, "subscribe")
    })
    .await;
    wait_for(
        "the previous token to be deleted on the first Welcome",
        LONG,
        || !files.previous().exists(),
    )
    .await;
    // Now the primary refuses the new token, and drops the link.
    fake.refuse(&["tok-NEW"]);
    fake.close_with(1000, "bye");
    wait_for("two more attempts", LONG, || fake.upgrades().len() >= 3).await;
    let bearers = fake.bearers();
    assert!(
        bearers.iter().all(|b| b.as_deref() == Some("tok-NEW")),
        "the previous token was presented after the new one worked: {bearers:?}"
    );
    fake.assert_no_rotate();
}

// Kills: "4002 deletes the token"; a 4002 waited out like any other close.
#[tokio::test]
async fn close_4002_reconnects_at_once_with_the_token_now_on_disk_and_deletes_nothing() {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let files = Files::with("tok-FIRST", &wss(fake.port));
    let _sat = start_sat(&wss(fake.port), Some(key.identity.pin()), &files.token);
    fake.wait_frame("the satellite's subscribe", |f| {
        frame_type_is(f, "subscribe")
    })
    .await;
    assert_eq!(fake.bearers(), vec![Some("tok-FIRST".to_string())]);
    // Another run of `uplink secure` put a new token on disk meanwhile.
    uplink_cli::write_token(&files.token, "tok-SECOND").unwrap();
    let closed_at = Instant::now();
    fake.close_with(CLOSE_TOKEN_REPLACED, "token replaced");
    wait_for("the reconnect", LONG, || fake.upgrades().len() >= 2).await;
    let (at, bearer) = fake.upgrades()[1].clone();
    assert_eq!(
        bearer.as_deref(),
        Some("tok-SECOND"),
        "the token re-read from disk"
    );
    assert!(
        at - closed_at < Duration::from_millis(900),
        "reconnected after {:?}: a 4002 is not waited out with the backoff",
        at - closed_at
    );
    assert_eq!(
        files.token_now().as_deref(),
        Some("tok-SECOND"),
        "the token was kept"
    );
    fake.assert_no_rotate();
}

// Kills: "rotate sent without a code" (from the daemon), over every kind of
// link and through reconnects.
#[tokio::test]
async fn the_daemon_never_asks_to_rotate_its_token_on_its_own() {
    let key = new_key();
    let pinned = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let plain = fake_primary(None, Mode::Ws).await;
    let a = Files::with("tok-PINNED", &wss(pinned.port));
    let b = Files::with("tok-PLAIN", &ws(plain.port));
    let _pinned_sat = start_sat(&wss(pinned.port), Some(key.identity.pin()), &a.token);
    let _plain_sat = start_sat(&ws(plain.port), None, &b.token);
    for fake in [&pinned, &plain] {
        fake.wait_frame("the satellite's subscribe", |f| {
            frame_type_is(f, "subscribe")
        })
        .await;
        fake.close_with(1000, "bye");
    }
    wait_for("both to reconnect", LONG, || {
        pinned.upgrades().len() >= 2 && plain.upgrades().len() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    pinned.assert_no_rotate();
    plain.assert_no_rotate();
}

// ══ 8. the relay of a pairing link ════════════════════════════════════════════

/// The local Mac asks for a phone code through the satellite; the fake primary
/// answers with `server_url` and `server_fingerprint` of its choosing (code
/// `123456`). What answers the Mac's own request id (a `DevicePairing`, or a
/// `DeviceAdminError` when the satellite refuses the link), and the pairing id
/// the primary used.
async fn relayed_pairing_reply(
    fake: &FakePrimary,
    mac: &mut Conn,
    server_url: &str,
    server_fingerprint: Option<&str>,
) -> (ServerMsg, String) {
    let rid = request_id();
    mac.send(&ClientMsg::DevicePairStart {
        request_id: rid.clone(),
        name_hint: None,
        satellite: None,
        admin: None,
        egress: None,
        origin: None,
    })
    .await;
    let asked = fake
        .wait_frame("the relayed pair start", |f| {
            frame_type_is(f, "device_pair_start")
                && !f["msg"]["request_id"].as_str().unwrap_or("").is_empty()
        })
        .await;
    let upstream_id = asked["msg"]["request_id"].as_str().unwrap().to_string();
    // Mark it consumed so the next call waits for a new one.
    fake.shared
        .seen
        .lock()
        .unwrap()
        .frames
        .retain(|f| f["msg"]["request_id"] != upstream_id.as_str());
    let pairing_id = format!("p-{upstream_id}");
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::DevicePairing {
            request_id: upstream_id,
            pairing_id: pairing_id.clone(),
            code: "123456".into(),
            server_url: server_url.to_string(),
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            server_fingerprint: server_fingerprint.map(str::to_string),
        },
    });
    let want = rid.clone();
    let reply = mac
        .next_matching("the answer to the Mac's pair start", move |m| {
            matches!(m, ServerMsg::DevicePairing { request_id, .. }
                | ServerMsg::DeviceAdminError { request_id, .. } if *request_id == want)
        })
        .await;
    (reply, pairing_id)
}

/// What the Mac is given for a pairing it expects to succeed, as
/// `(server_url, server_fingerprint, pairing_id)`.
async fn relayed_pairing(
    fake: &FakePrimary,
    mac: &mut Conn,
    server_url: &str,
    server_fingerprint: Option<&str>,
) -> (String, Option<String>, String) {
    match relayed_pairing_reply(fake, mac, server_url, server_fingerprint).await {
        (
            ServerMsg::DevicePairing {
                server_url,
                server_fingerprint,
                pairing_id,
                ..
            },
            _,
        ) => (server_url, server_fingerprint, pairing_id),
        (other, _) => panic!("the Mac was not given the pairing link for {server_url}: {other:?}"),
    }
}

/// The satellite drops a link it will not relay: the Mac is told
/// `pairing_link_refused` (never a `DevicePairing`) and a `device_pair_cancel`
/// for that pairing goes up to the primary.
async fn assert_pairing_link_refused(fake: &FakePrimary, mac: &mut Conn, sent: &str) {
    let (reply, pairing_id) =
        relayed_pairing_reply(fake, mac, sent, Some("DEAD BEEF DEAD BEEF")).await;
    match reply {
        ServerMsg::DeviceAdminError { reason, .. } => {
            assert_eq!(reason, "pairing_link_refused", "for {sent}")
        }
        other => panic!("the Mac was given a link for {sent}: {other:?}"),
    }
    fake.wait_frame("the cancel of the refused pairing", |f| {
        frame_type_is(f, "device_pair_cancel") && msg_of(f).0["pairing_id"] == pairing_id.as_str()
    })
    .await;
    mac.sync().await;
    assert!(
        !mac.take_all()
            .iter()
            .any(|m| matches!(m, ServerMsg::DevicePairing { .. })),
        "a DevicePairing reached the Mac for {sent}"
    );
}

/// A satellite on `fake`, and its local Mac at admin level `full`.
async fn relay_rig(fake: &FakePrimary, url: &str, pin: Option<&str>, files: &Files) -> (Sat, Conn) {
    let sat = start_sat(url, pin, &files.token);
    fake.wait_frame("the satellite's subscribe", |f| {
        frame_type_is(f, "subscribe")
    })
    .await;
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::DeviceAdminLevel {
            level: SatelliteAdmin::Full,
            pair_from: vec![HOST.into()],
        },
    });
    let mut mac = follower(&sat).await;
    mac.next_matching("the level", |m| {
        matches!(
            m,
            ServerMsg::DeviceAdminLevel {
                level: SatelliteAdmin::Full,
                ..
            }
        )
    })
    .await;
    (sat, mac)
}

const FORGED_FP: &str = "FORGEDforgedFORGEDforgedFORGEDforgedFORGED0";

/// The query every hostile link below starts from: a good link.
const GOOD_QUERY: &str = "v=1&host=10.0.0.5&port=47101&code=123456";

/// Links a satellite must never relay, whatever its pin: not rebuildable into
/// exactly the four parameters. `(what is wrong, the link)`.
fn broken_links() -> Vec<(&'static str, String)> {
    let q = GOOD_QUERY;
    vec![
        (
            "an unknown parameter",
            format!("nostromo://pair?{q}&extra=1"),
        ),
        ("a fragment", format!("nostromo://pair?{q}#fp={FORGED_FP}")),
        (
            "userinfo in the authority",
            format!("nostromo://evil@pair?{q}"),
        ),
        ("another scheme", format!("https://pair?{q}")),
        (
            "a repeated code",
            format!("nostromo://pair?{q}&code=123456"),
        ),
        (
            "a code that is not the frame's own",
            "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=654321".to_string(),
        ),
        (
            "another version",
            "nostromo://pair?v=2&host=10.0.0.5&port=47101&code=123456".to_string(),
        ),
        (
            "no code",
            "nostromo://pair?v=1&host=10.0.0.5&port=47101".to_string(),
        ),
        (
            "a slash smuggled into the host",
            "nostromo://pair?v=1&host=10.0.0.5%2Fevil&port=47101&code=123456".to_string(),
        ),
        (
            "an at sign smuggled into the host",
            "nostromo://pair?v=1&host=a%40b&port=47101&code=123456".to_string(),
        ),
        (
            "port 0",
            "nostromo://pair?v=1&host=10.0.0.5&port=0&code=123456".to_string(),
        ),
        (
            "a port past 65535",
            "nostromo://pair?v=1&host=10.0.0.5&port=65536&code=123456".to_string(),
        ),
        (
            "a broken percent escape",
            "nostromo://pair?v=1&host=10.0.0.5%G1&port=47101&code=123456".to_string(),
        ),
        (
            "a parameter with no value separator",
            format!("nostromo://pair?{q}&fp"),
        ),
    ]
}

// Kills: "relay keeps the primary's fp on a plaintext link"; "names compared
// without decoding".
#[tokio::test]
async fn over_a_plaintext_link_a_clean_link_reaches_the_local_mac_unchanged_and_the_primarys_fingerprint_does_not(
) {
    let fake = fake_primary(None, Mode::Ws).await;
    let files = Files::with("tok-RELAY", &ws(fake.port));
    let (_sat, mut mac) = relay_rig(&fake, &ws(fake.port), None, &files).await;
    let sent = format!("nostromo://pair?{GOOD_QUERY}");
    let (url, fingerprint, pairing_id) =
        relayed_pairing(&fake, &mut mac, &sent, Some("DEAD BEEF DEAD BEEF")).await;
    assert_eq!(url, sent, "the link is relayed unchanged");
    assert_eq!(fingerprint, None, "a fingerprint from a plaintext primary");

    // Names and values the primary percent-encoded come out decoded, in the
    // one fixed order.
    let (url, fingerprint, _) = relayed_pairing(
        &fake,
        &mut mac,
        "nostromo://pair?port=47101&%76=1&code=123456&h%6Fst=10%2E0%2E0%2E5",
        None,
    )
    .await;
    assert_eq!(url, sent, "a rebuilt link, not the primary's bytes");
    assert_eq!(fingerprint, None);

    // A secured outcome is relayed unchanged.
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::DevicePairOutcome {
            pairing_id: pairing_id.clone(),
            outcome: PairOutcomeKind::Secured,
            name: Some("Ada's iPhone".into()),
            kind: Some(DeviceKind::Iphone),
            replaced: false,
        },
    });
    match mac
        .next_matching("the outcome", |m| {
            matches!(m, ServerMsg::DevicePairOutcome { .. })
        })
        .await
    {
        ServerMsg::DevicePairOutcome {
            pairing_id: id,
            outcome,
            name,
            kind,
            replaced,
        } => {
            assert_eq!(id, pairing_id);
            assert_eq!(outcome, PairOutcomeKind::Secured);
            assert_eq!(name.as_deref(), Some("Ada's iPhone"));
            assert_eq!(kind, Some(DeviceKind::Iphone));
            assert!(!replaced);
        }
        _ => unreachable!(),
    }
}

// Kills: "relay keeps the primary's fp on a plaintext link"; "names compared
// without decoding"; "unknown parameter passed through".
#[tokio::test]
async fn over_a_plaintext_link_a_pairing_link_with_an_fp_or_anything_else_unexpected_is_refused_and_cancelled(
) {
    let fake = fake_primary(None, Mode::Ws).await;
    let files = Files::with("tok-RELAY", &ws(fake.port));
    let (_sat, mut mac) = relay_rig(&fake, &ws(fake.port), None, &files).await;
    let q = GOOD_QUERY;
    let mut hostile = vec![
        ("fp spelt f%70", format!("nostromo://pair?{q}&f%70=FORGED")),
        ("fp spelt %66p", format!("nostromo://pair?{q}&%66p=FORGED")),
        ("an upper-case FP", format!("nostromo://pair?{q}&FP=FORGED")),
        ("a plain fp", format!("nostromo://pair?{q}&fp={FORGED_FP}")),
        ("a repeated fp", format!("nostromo://pair?{q}&fp=A&fp=B")),
        ("an empty fp", format!("nostromo://pair?{q}&fp=")),
    ];
    hostile.extend(broken_links());
    for (what, sent) in hostile {
        eprintln!("refusing: {what}");
        assert_pairing_link_refused(&fake, &mut mac, &sent).await;
    }
    // The same rig still relays a good link afterwards.
    let sent = format!("nostromo://pair?{q}");
    let (url, _, _) = relayed_pairing(&fake, &mut mac, &sent, None).await;
    assert_eq!(url, sent);
}

/// `tests/fixtures/tls/pair-link-with-fp.json`'s link up to and including
/// `&fp=`, its host, port and code. (The fixture's key is a public key only, so
/// no identity has its pin: the tests put this satellite's own pin after the
/// prefix.)
fn fixture_link_prefix() -> String {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tls/pair-link-with-fp.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let url = v["url"].as_str().unwrap();
    let fp = v["fp"].as_str().unwrap();
    assert_eq!(v["code"], "123456", "the relay helper sends code 123456");
    let prefix = url.strip_suffix(fp).expect("the url ends with its fp");
    assert_eq!(
        prefix,
        format!(
            "nostromo://pair?v={}&host={}&port={}&code={}&fp=",
            v["v"],
            v["host"].as_str().unwrap(),
            v["port"],
            v["code"].as_str().unwrap()
        )
    );
    prefix.to_string()
}

// Kills: "names compared without decoding".
#[tokio::test]
async fn over_a_pinned_link_the_pairing_link_carries_exactly_the_satellites_own_pin_whatever_the_primary_sent(
) {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let pin = key.identity.pin().to_string();
    let files = Files::with("tok-RELAY", &wss(fake.port));
    let (_sat, mut mac) = relay_rig(&fake, &wss(fake.port), Some(&pin), &files).await;
    let mine = fingerprint_of(key.identity.spki_der());
    let prefix = fixture_link_prefix();
    // The fixture's link with this satellite's own pin where its fp was.
    let expected = format!("{prefix}{}", pin_part(&pin));
    let without_fp = prefix.strip_suffix("&fp=").unwrap().to_string();
    let q = GOOD_QUERY;
    for (what, sent, fingerprint) in [
        (
            "the primary's own fp",
            format!("{prefix}{FORGED_FP}"),
            Some("DEAD BEEF DEAD BEEF"),
        ),
        ("no fp", without_fp.clone(), None),
        (
            "the parameters in another order, percent-encoded",
            "nostromo://pair?port=47101&%76=1&code=123456&h%6Fst=192%2E168%2E1%2E20".to_string(),
            None,
        ),
        (
            "fp spelt f%70 (the same name once decoded)",
            format!("{without_fp}&f%70={FORGED_FP}"),
            None,
        ),
        (
            "fp spelt %66%70 with the satellite's own pin",
            format!("{without_fp}&%66%70={}", pin_part(&pin)),
            None,
        ),
    ] {
        let (url, got, _) = relayed_pairing(&fake, &mut mac, &sent, fingerprint).await;
        assert_eq!(url, expected, "{what}");
        assert!(!url.contains("FORGED"), "{what}: {url}");
        assert_eq!(got.as_deref(), Some(mine.as_str()), "{what}");
    }
    // A plain good link also gets the pin, and nothing else of the primary's.
    let (url, _, _) = relayed_pairing(
        &fake,
        &mut mac,
        &format!("nostromo://pair?{q}&fp={FORGED_FP}"),
        None,
    )
    .await;
    assert_eq!(url, format!("nostromo://pair?{q}&fp={}", pin_part(&pin)));
}

// Kills: "unknown parameter passed through"; "names compared without decoding".
#[tokio::test]
async fn over_a_pinned_link_a_pairing_link_with_an_unknown_parameter_or_another_defect_is_refused_and_cancelled(
) {
    let key = new_key();
    let fake = fake_primary(Some(acceptor_of(&key.identity)), Mode::Ws).await;
    let pin = key.identity.pin().to_string();
    let files = Files::with("tok-RELAY", &wss(fake.port));
    let (_sat, mut mac) = relay_rig(&fake, &wss(fake.port), Some(&pin), &files).await;
    let q = GOOD_QUERY;
    let mut hostile = vec![
        ("an upper-case FP", format!("nostromo://pair?{q}&FP=x")),
        (
            "an unknown parameter",
            format!("nostromo://pair?{q}&extra=1"),
        ),
        (
            "an unknown parameter beside the fp",
            format!("nostromo://pair?{q}&fp={FORGED_FP}&extra=1"),
        ),
        ("a repeated fp", format!("nostromo://pair?{q}&fp=A&fp=B")),
        (
            "a repeated fp, once encoded",
            format!("nostromo://pair?{q}&fp=A&%66p=B"),
        ),
    ];
    hostile.extend(broken_links());
    for (what, sent) in hostile {
        eprintln!("refusing: {what}");
        assert_pairing_link_refused(&fake, &mut mac, &sent).await;
    }
    let (url, _, _) = relayed_pairing(&fake, &mut mac, &format!("nostromo://pair?{q}"), None).await;
    assert_eq!(url, format!("nostromo://pair?{q}&fp={}", pin_part(&pin)));
}

// ══ 9. mixed versions ═════════════════════════════════════════════════════════

#[tokio::test]
async fn a_plaintext_satellite_still_works_with_a_primary_without_tls() {
    let rig = Rig::new().await;
    let (_, token) = enrol(&rig);
    let files = Files::with(&token, &ws(rig.ws_port));
    let sat = start_sat(&ws(rig.ws_port), None, &files.token);
    wait_for("the plaintext uplink", LONG, || connected(&rig)).await;
    let mut watcher = rig.unix(vec![Topic::MotherJobs], false).await;
    sat.server.broadcast(jobs_frame("PLAIN-title"));
    watcher
        .next_matching("the jobs", |m| matches!(m, ServerMsg::MotherJobs { .. }))
        .await;
}

#[tokio::test]
async fn a_plaintext_uplink_tells_the_local_mac_it_is_plaintext_with_no_server_key() {
    let rig = Rig::new().await;
    let (_, token) = enrol(&rig);
    let files = Files::with(&token, &ws(rig.ws_port));
    let sat = start_sat(&ws(rig.ws_port), None, &files.token);
    wait_for("the plaintext uplink", LONG, || connected(&rig)).await;
    let mut mac = follower(&sat).await;
    let state = wait_security(&mut mac, "plaintext", LONG).await;
    assert_eq!(state["host"], HOST);
    assert!(state.get("server_fingerprint").is_none(), "{state}");
    assert!(state.get("seen_fingerprint").is_none(), "{state}");
}

#[tokio::test]
async fn an_old_style_satellite_under_require_tls_is_refused_426_backs_off_and_keeps_its_token() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    let (_, token) = enrol(&rig);
    let proxy = proxy_to(rig.ws_port).await;
    let files = Files::with(&token, &ws(proxy.port));
    let _sat = start_sat(&ws(proxy.port), None, &files.token);
    wait_for("three attempts", LONG, || proxy.count() >= 3).await;
    let t = proxy.times();
    assert!(
        t[1] - t[0] >= Duration::from_millis(900),
        "{:?}",
        t[1] - t[0]
    );
    assert!(
        t[2] - t[1] >= Duration::from_millis(1800),
        "{:?}",
        t[2] - t[1]
    );
    assert!(!connected(&rig));
    assert_eq!(
        files.token_now().as_deref(),
        Some(token.as_str()),
        "the token is kept"
    );
}

#[tokio::test]
async fn a_plaintext_uplink_under_require_tls_tells_the_local_mac_a_secure_link_is_needed() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    let (_, token) = enrol(&rig);
    let files = Files::with(&token, &ws(rig.ws_port));
    let sat = start_sat(&ws(rig.ws_port), None, &files.token);
    let mut mac = follower(&sat).await;
    let state = wait_security(&mut mac, "secure_link_needed", LONG).await;
    assert_eq!(state["host"], HOST);
    assert_eq!(files.token_now().as_deref(), Some(token.as_str()));
}

// Kills: "silent close reported as key changed"; "falls back to ws:// on TLS
// failure" (the primary would admit the token over ws://).
#[tokio::test]
async fn a_pinned_satellite_dialling_a_primary_without_tls_never_falls_back_and_is_not_key_changed()
{
    let rig = Rig::new().await;
    let (_, token) = enrol(&rig);
    let (pin, _) = vector();
    let files = Files::with(&token, &wss(rig.ws_port));
    let sat = start_sat(&wss(rig.ws_port), Some(&pin), &files.token);
    let mut mac = follower(&sat).await;
    wait_security(&mut mac, "pinned", LONG).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(!connected(&rig), "admitted: the uplink fell back to ws://");
    assert_eq!(host_summary(&rig).last_seen_at, None);
    mac.sync().await;
    let states: Vec<Value> = security_states(&mac);
    assert!(
        states.iter().all(|s| s["uplink_security"] != "key_changed"),
        "a silent close was called a key change: {states:?}"
    );
}

// ══ 10. privacy ═══════════════════════════════════════════════════════════════

// Kills: "trace logs the token or code".
#[tokio::test]
async fn no_token_code_key_or_frame_text_reaches_any_log_line_while_pairing_securing_and_uplinking()
{
    let rig = Rig::new().await;
    let id = secure(&rig);
    let rig_pem = rig_key_pem(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let mut codes = Vec::new();

    // Pair over pinned TLS.
    let files = Files::new();
    std::fs::write(&files.config, config_text("ws://old:1", &files.token)).unwrap();
    let c1 = satellite_code(&mut admin).await;
    codes.push(c1.clone());
    let (exit, text) = run_pair(&files, &wss(rig.ws_port), Some(id.pin()), &c1).await;
    assert_eq!(exit, 0, "{text}");
    let t0 = files.token_now().unwrap();

    // A pinned daemon publishing text.
    let a = start_sat(&wss(rig.ws_port), Some(id.pin()), &files.token);
    wait_for("the pinned uplink", LONG, || connected(&rig)).await;
    let mut watcher = rig.unix(vec![Topic::MotherJobs], false).await;
    a.server.broadcast(jobs_frame("LOG-MARKER-title"));
    watcher
        .next_matching("the jobs", |m| matches!(m, ServerMsg::MotherJobs { .. }))
        .await;

    // A refused and a granted `uplink secure`.
    let guess = wrong_code(&satellite_code(&mut admin).await);
    codes.push(guess.clone());
    let (exit, _) = run_secure(&files, id.pin(), &guess, &wss(rig.ws_port), None).await;
    assert_eq!(exit, EXIT_FAILED);
    let c2 = satellite_code(&mut admin).await;
    codes.push(c2.clone());
    let (exit, text) = run_secure(&files, id.pin(), &c2, &wss(rig.ws_port), None).await;
    assert_eq!(exit, 0, "{text}");
    let t1 = files.token_now().unwrap();

    // The restarted daemon promotes the new token.
    let b = start_sat(&wss(rig.ws_port), Some(id.pin()), &files.token);
    wait_for("the previous token to go", LONG, || {
        !files.previous().exists()
    })
    .await;
    drop(b);

    // Another key, and a plaintext primary sending frames that do not decode.
    let impostor = new_key();
    let other = fake_primary(Some(acceptor_of(&impostor.identity)), Mode::Ws).await;
    let c_files = Files::with("tok-C-not-logged", &wss(other.port));
    let c = start_sat(&wss(other.port), Some(id.pin()), &c_files.token);
    let mut mac = follower(&c).await;
    wait_security(&mut mac, "key_changed", LONG).await;
    let plain = fake_primary(None, Mode::Ws).await;
    let d_files = Files::with("tok-D-not-logged", &ws(plain.port));
    let _d = start_sat(&ws(plain.port), None, &d_files.token);
    plain
        .wait_frame("the subscribe", |f| frame_type_is(f, "subscribe"))
        .await;
    plain.send_raw(
        r#"{"uplink":"server","msg":{"type":"no_such_frame","text":"DECODE-MARKER-k2Vw"}}"#,
    );
    plain
        .send_raw(r#"{"uplink":"server","msg":{"type":"devices","devices":"DECODE-MARKER-k2Vw"}}"#);
    tokio::time::sleep(Duration::from_millis(500)).await;

    let logs = captured_logs();
    assert_no_key_material(&logs, &rig_pem, "the log");
    assert_no_key_material(&logs, &impostor.key_pem, "the log");
    for (what, secret) in [
        ("the paired token", t0.as_str()),
        ("the rotated token", t1.as_str()),
        ("a token the impostor might have seen", "tok-C-not-logged"),
        ("a plaintext satellite's token", "tok-D-not-logged"),
    ] {
        assert!(!logs.contains(secret), "{what} was logged");
        assert!(
            !logs.contains(&token_hash(secret)),
            "{what}'s hash was logged"
        );
    }
    for code in &codes {
        assert!(!contains_digit_run(&logs, code), "a code was logged");
    }
    assert!(!logs.contains("LOG-MARKER"), "frame text was logged");
    assert!(
        !logs.contains("DECODE-MARKER"),
        "decode-error text was logged"
    );
}

// ══ status ════════════════════════════════════════════════════════════════════

async fn run_status(url: &str, pin: Option<&str>) -> String {
    run_status_with_token(url, pin, None).await
}

async fn run_status_with_token(url: &str, pin: Option<&str>, token_path: Option<&Path>) -> String {
    let mut out: Vec<u8> = Vec::new();
    let r = uplink_cli::status(url, pin, token_path, &mut out).await;
    let mut text = String::from_utf8_lossy(&out).into_owned();
    if let Err(e) = r {
        text.push_str(&format!("\n{e:#}"));
    }
    text
}

// Kills: "status probe sends the token"; key changed reported as unreachable.
#[tokio::test]
async fn status_prints_the_url_the_pin_and_what_the_probe_found_and_sends_nothing() {
    let key = new_key();
    let bare = fake_primary(Some(acceptor_of(&key.identity)), Mode::Bare).await;
    let pin = key.identity.pin().to_string();
    let fp = fingerprint_of(key.identity.spki_der());
    let url = wss(bare.port);

    let text = run_status(&url, Some(&pin)).await;
    assert!(text.contains(&url), "{text}");
    assert!(text.contains(&format!("pinned: yes ({fp})")), "{text}");
    assert!(text.contains("key matches"), "{text}");

    let (other, other_fp) = vector();
    let text = run_status(&url, Some(&other)).await;
    assert!(
        text.contains(&format!("pinned: yes ({other_fp})")),
        "{text}"
    );
    assert_eq!(fp_of_pin(&other), other_fp);
    assert!(text.contains(&format!("key changed: now {fp}")), "{text}");

    let text = run_status(&wss(dead_port()), Some(&pin)).await;
    assert!(text.contains("unreachable"), "{text}");

    let text = run_status(&ws(bare.port), None).await;
    assert!(text.contains("pinned: no"), "{text}");
    assert!(text.contains("plaintext (ws://)"), "{text}");

    let text = run_status(&url, None).await;
    assert!(text.contains("pinned: no"), "{text}");

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        bare.app_bytes(),
        0,
        "status sent something after the handshake"
    );
}

// A secured token under a ws:// url says what to do, not "restart".

// Kills: "status says nothing about a secured token under ws://".
#[tokio::test]
async fn status_says_to_secure_again_when_a_secured_token_sits_under_a_ws_url_and_only_then() {
    let files = Files::with("tok-NEW", &ws(dead_port()));
    let url = ws(dead_port());

    let text = run_status_with_token(&url, None, Some(&files.token)).await;
    assert!(
        !text.contains(uplink_cli::RESECURE_LINE),
        "no marker, yet: {text}"
    );

    files.as_secure_left_them("tok-NEW", "tok-OLD");
    let text = run_status_with_token(&url, None, Some(&files.token)).await;
    assert!(text.contains(uplink_cli::RESECURE_LINE), "{text}");
    assert!(text.contains(&url), "{text}");

    // A wss:// url under the same marker is how it should be.
    let text = run_status_with_token(&wss(dead_port()), None, Some(&files.token)).await;
    assert!(
        !text.contains(uplink_cli::RESECURE_LINE),
        "a wss:// url was told to secure again: {text}"
    );
}

// ══ the daemon's stuck states ═════════════════════════════════════════════════

// Kills: "a secured token under ws:// always says restart".
#[tokio::test]
async fn a_plaintext_daemon_with_a_secured_token_whose_config_still_says_ws_says_resecure_needed_and_never_dials(
) {
    let spy = fake_primary(None, Mode::Ws).await;
    let files = Files::with("tok-OLD", &ws(spy.port));
    files.as_secure_left_them("tok-NEW", "tok-OLD");
    let sat = start_sat_with_config_path(&ws(spy.port), None, &files.token, Some(&files.config));
    let mut mac = follower(&sat).await;
    wait_security(&mut mac, "resecure_needed", LONG).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        spy.accepts(),
        0,
        "the daemon dialled ws:// with a secured token"
    );
    assert_ne!(
        latest_security(&mac).unwrap()["uplink_security"],
        "restart_needed"
    );
}

#[tokio::test]
async fn a_plaintext_daemon_with_a_secured_token_whose_config_now_says_wss_says_restart_needed() {
    let (pin, _) = vector();
    for (what, config) in [("wss://", true), ("no config file at all", false)] {
        let spy = fake_primary(None, Mode::Ws).await;
        let files = Files::with("tok-OLD", &ws(spy.port));
        files.as_secure_left_them("tok-NEW", "tok-OLD");
        if config {
            std::fs::write(
                &files.config,
                format!(
                    "{}pin = \"{pin}\"\n",
                    config_text(&wss(spy.port), &files.token)
                ),
            )
            .unwrap();
        } else {
            std::fs::remove_file(&files.config).unwrap();
        }
        let sat =
            start_sat_with_config_path(&ws(spy.port), None, &files.token, Some(&files.config));
        let mut mac = follower(&sat).await;
        wait_security(&mut mac, "restart_needed", LONG).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            latest_security(&mac).unwrap()["uplink_security"],
            "restart_needed",
            "config: {what}"
        );
        assert_eq!(spy.accepts(), 0, "the daemon dialled ws:// ({what})");
    }
}

// Kills: "a refused [uplink] config stops the daemon silently".
#[tokio::test]
async fn a_refused_uplink_config_tells_the_local_mac_config_refused_and_never_dials() {
    let (pin, _) = vector();
    for (what, url, pin) in [
        ("a pin on ws://", "ws", pin.as_str()),
        ("a malformed pin", "wss", "sha256/not-a-pin"),
    ] {
        let spy = fake_primary(None, Mode::Ws).await;
        let url = match url {
            "ws" => ws(spy.port),
            _ => wss(spy.port),
        };
        let files = Files::with("tok-REFUSED", &url);
        let sat = start_sat(&url, Some(pin), &files.token);
        let mut mac = follower(&sat).await;
        wait_security(&mut mac, "config_refused", LONG).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            latest_security(&mac).unwrap()["uplink_security"],
            "config_refused",
            "{what}"
        );
        assert_eq!(spy.accepts(), 0, "the daemon dialled with {what}");
    }
}

// ══ uplink secure: the config is checked first, and kept ══════════════════════

/// Everything `uplink secure` refusing for a config it cannot edit must leave
/// alone, and the primary's side of it: no rotation was asked for (the code is
/// still good, no pending token).
async fn assert_secure_refused_before_the_rotation(
    rig: &Rig,
    id: &Identity,
    sat_id: &str,
    code: &str,
    files: &Files,
    before: &(Option<String>, Option<String>, bool, String),
    run: &(i32, String),
) {
    let (exit, text) = run;
    assert_eq!(*exit, EXIT_FAILED, "{text}");
    assert!(
        text.lines().any(|l| l.starts_with("Nothing was changed:")),
        "{text}"
    );
    assert_eq!(&files.snapshot(), before, "a refusal changed the disk");
    assert!(
        record(rig, sat_id)["pending_token_hash"].is_null(),
        "the primary was asked to rotate the token: {}",
        record(rig, sat_id)
    );
    code_still_good(rig, id, code).await;
}

// Kills: "config not checked before the rotate".
#[tokio::test]
async fn uplink_secure_with_an_inline_uplink_table_is_refused_before_the_primary_is_asked_anything()
{
    let (rig, id, sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    std::fs::write(
        &files.config,
        format!(
            "host_name = \"{HOST}\"\nuplink = {{ url = \"{}\", token_path = \"{}\" }}\n",
            ws(rig.ws_port),
            files.token.display()
        ),
    )
    .unwrap();
    let before = files.snapshot();
    let run = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_secure_refused_before_the_rotation(&rig, &id, &sat_id, &code, &files, &before, &run)
        .await;
    assert!(!run.1.contains(&t0), "the token was printed");
}

// Kills: "config not checked before the rotate".
#[tokio::test]
async fn uplink_secure_with_a_config_file_it_cannot_write_is_refused_before_the_primary_is_asked_anything(
) {
    use std::os::unix::fs::PermissionsExt;
    // Root writes through a read-only file; the check is for the account that
    // runs nostromd.
    // SAFETY: geteuid cannot fail and has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: running as root, 0400 does not stop a write");
        return;
    }
    let (rig, id, sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    std::fs::set_permissions(&files.config, std::fs::Permissions::from_mode(0o400)).unwrap();
    let before = files.snapshot();
    let run = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    std::fs::set_permissions(&files.config, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_secure_refused_before_the_rotation(&rig, &id, &sat_id, &code, &files, &before, &run)
        .await;
}

// Kills: "other top-level tables dropped".
#[tokio::test]
async fn uplink_secure_changes_only_the_url_and_adds_the_pin_keeping_every_other_line_and_the_files_privacy(
) {
    const RELAY_TOKEN: &str = "rly_TEST_not_a_real_secret_0123456789";
    install_log_capture();
    let (rig, id, _sat_id, t0) = primary_with_satellite().await;
    let mut admin = rig.unix(vec![], false).await;
    let code = satellite_code(&mut admin).await;
    let files = Files::with(&t0, &ws(rig.ws_port));
    let old_url_line = format!("url = \"{}\" # my uplink", ws(rig.ws_port));
    let before = format!(
        "# my satellite, hand-edited\nhost_name = \"{HOST}\"\n\n[uplink]\n# where the primary listens\n{old_url_line}\ntoken_path = \"{}\"\negress = \"personal\"\nshare_transcripts = false\n\n[relay] # the relay\n# not for the log\ntoken = \"{RELAY_TOKEN}\"\n\n[push]\n# push settings\nenabled = false\n\n[devices]\n# devices settings\nrequire_tls = false\n",
        files.token.display()
    );
    std::fs::write(&files.config, &before).unwrap();

    let (exit, out) = run_secure(&files, id.pin(), &code, &ws(rig.ws_port), None).await;
    assert_eq!(exit, 0, "{out}");

    let after = files.config_now();
    let new_url_line = format!("url = \"{}\" # my uplink", wss(rig.ws_port));
    let pin_line = format!("pin = \"{}\"", id.pin());
    let expected: Vec<String> = before
        .lines()
        .map(|l| {
            if l == old_url_line {
                new_url_line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    let (pins, rest): (Vec<&str>, Vec<&str>) = after.lines().partition(|l| l.starts_with("pin ="));
    assert_eq!(pins, vec![pin_line.as_str()], "{after}");
    assert_eq!(
        rest, expected,
        "only the url line changed (its comment kept) and a pin line was added:\n{after}"
    );
    let doc: toml::Table = toml::from_str(&after).unwrap();
    assert_eq!(doc["uplink"]["pin"].as_str(), Some(id.pin()), "{after}");
    assert_eq!(doc["relay"]["token"].as_str(), Some(RELAY_TOKEN), "{after}");
    assert_eq!(mode_of(&files.config), 0o600);

    // Nothing of the file is echoed or logged.
    let logs = captured_logs();
    for line in before.lines().filter(|l| l.trim().len() > 8) {
        assert!(!out.contains(line), "the command printed `{line}`");
    }
    assert!(!out.contains(RELAY_TOKEN));
    assert!(!logs.contains("rly_TEST") && !logs.contains("not for the log"));
}

// ══ uplink pair / secure refuse root ══════════════════════════════════════════

#[test]
fn root_and_sudo_are_refused_and_an_ordinary_account_is_not() {
    use std::ffi::OsStr;
    assert!(uplink_cli::refuses_root(0, None));
    assert!(uplink_cli::refuses_root(501, Some(OsStr::new("501"))));
    assert!(!uplink_cli::refuses_root(501, None));
}

/// Run `nostromo <args>` as if under sudo (`SUDO_UID` set), with nothing of this
/// machine's environment: its stdout, its exit code, and what is left in its
/// otherwise empty home.
fn nostromo_under_sudo(args: &[&str]) -> (String, Option<i32>, Vec<String>) {
    let home = TempDir::new().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_nostromo"))
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .env("SUDO_UID", "501")
        .output()
        .expect("run the nostromo binary");
    let left: Vec<String> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code(),
        left,
    )
}

// Kills: "uplink secure / pair run under sudo".
#[test]
fn uplink_secure_and_uplink_pair_under_sudo_say_to_run_as_the_nostromd_account_and_touch_nothing() {
    let pin = format!("sha256/{}", "A".repeat(43));
    for args in [
        vec!["uplink", "secure", "--pin", pin.as_str(), "123456"],
        vec![
            "uplink",
            "pair",
            "--url",
            "wss://127.0.0.1:1",
            "--pin",
            pin.as_str(),
            "123456",
        ],
    ] {
        let (stdout, code, left) = nostromo_under_sudo(&args);
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            vec![uplink_cli::ROOT_REFUSAL],
            "{args:?}"
        );
        assert_eq!(code, Some(1), "{args:?}");
        assert!(left.is_empty(), "{args:?} left {left:?} in the home");
    }
}
