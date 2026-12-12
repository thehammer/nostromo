//! TLS clients for the device listener's own port. A `#[path]` include, after
//! `#[path = "support/ws_rig.rs"] mod rig;` and
//! `#[path = "support/watch_rig.rs"] mod watch;`, as
//! `#[path = "support/tls_rig.rs"] mod tls_rig;`.
//!
//! The client pins the way THE WIRE says a phone, an iPad, a watch or a
//! satellite must: SHA-256 over the end-entity certificate's P-256
//! SubjectPublicKeyInfo (the fixed 26-byte prefix and the 65-byte point that
//! follows it in the certificate), base64url without padding, after
//! `sha256/`. It is written here from that formula (sha2 and base64), never
//! taken from the daemon's `tls` module, so a daemon that pins the wrong bytes
//! cannot agree with itself. Chain, name and dates are not checked (the key is
//! pinned and the certificate is self-signed); the handshake signature is, with
//! the ring provider. Every handshake here is a real rustls handshake against
//! the real listener (`Rig`).

#![allow(dead_code)]

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::protocol::{ClientMsg, HelloRole, ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::tls::{self, Identity, TlsState};
use nostromo::ipc::uplink_wire::UplinkFrame;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme, SupportedProtocolVersion};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::rig::*;
use super::watch::{parse_response, Http};

// ── the pin, from the formula ─────────────────────────────────────────────────

/// The DER prefix of a P-256 SubjectPublicKeyInfo, up to the point.
pub const SPKI_PREFIX_HEX: &str = "3059301306072a8648ce3d020106082a8648ce3d030107034200";

pub fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex: {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The P-256 SPKI inside a DER certificate: the prefix and the 65 bytes after it.
pub fn spki_in_cert(cert_der: &[u8]) -> Option<Vec<u8>> {
    let prefix = unhex(SPKI_PREFIX_HEX);
    let at = cert_der
        .windows(prefix.len())
        .position(|w| w == prefix.as_slice())?;
    let end = at + prefix.len() + 65;
    (end <= cert_der.len() && cert_der[at + prefix.len()] == 0x04)
        .then(|| cert_der[at..end].to_vec())
}

/// `sha256/` + base64url-no-pad(SHA-256(spki)).
pub fn pin_of(spki_der: &[u8]) -> String {
    format!(
        "sha256/{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(spki_der))
    )
}

/// The first 8 bytes of SHA-256(spki), upper-case hex, four groups of four.
pub fn fingerprint_of(spki_der: &[u8]) -> String {
    let digest = Sha256::digest(spki_der);
    let h: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
    format!("{} {} {} {}", &h[..4], &h[4..8], &h[8..12], &h[12..])
}

/// A pin no daemon key has.
pub const WRONG_PIN: &str = "sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

// ── a pinned rustls client ────────────────────────────────────────────────────

struct PinnedVerifier {
    pin: String,
    algs: WebPkiSupportedAlgorithms,
}

impl std::fmt::Debug for PinnedVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedVerifier")
            .field("pin", &self.pin)
            .finish()
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let refused = || {
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )
        };
        let spki = spki_in_cert(end_entity.as_ref()).ok_or_else(refused)?;
        if pin_of(&spki) == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(refused())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// A client that trusts exactly the key whose pin is `pin`, offering `versions`
/// and ALPN `http/1.1`.
pub fn client_config_for(
    pin: &str,
    versions: &[&'static SupportedProtocolVersion],
) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let algs = provider.signature_verification_algorithms;
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .expect("protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
            pin: pin.to_string(),
            algs,
        }))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// [`client_config_for`] with rustls's default versions (TLS 1.3 and 1.2).
pub fn client_config(pin: &str) -> Arc<rustls::ClientConfig> {
    client_config_for(pin, rustls::DEFAULT_VERSIONS)
}

/// A TLS stream to `127.0.0.1:port`, by IP (no SNI), pinned to `pin`.
pub async fn tls_stream(port: u16, pin: &str) -> std::io::Result<TlsStream<TcpStream>> {
    tls_stream_with(port, client_config(pin), "127.0.0.1").await
}

/// A TLS stream with an explicit client config and server name (a DNS name
/// sends SNI; an IP address does not).
pub async fn tls_stream_with(
    port: u16,
    config: Arc<rustls::ClientConfig>,
    server_name: &str,
) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    let name = ServerName::try_from(server_name.to_string()).expect("a server name");
    tokio::time::timeout(READ_TIMEOUT, TlsConnector::from(config).connect(name, tcp))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "TLS handshake"))?
}

/// [`tls_stream`] from the loopback source address `source` (a second client
/// address). `None` when this host cannot bind it (macOS has only 127.0.0.1).
pub async fn tls_stream_from(
    port: u16,
    pin: &str,
    source: IpAddr,
) -> Option<std::io::Result<TlsStream<TcpStream>>> {
    let socket = tokio::net::TcpSocket::new_v4().ok()?;
    socket.bind(std::net::SocketAddr::new(source, 0)).ok()?;
    let tcp = socket
        .connect(std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .await;
    let tcp = match tcp {
        Ok(tcp) => tcp,
        Err(e) => return Some(Err(e)),
    };
    let name = ServerName::try_from("127.0.0.1".to_string()).expect("a server name");
    Some(
        match tokio::time::timeout(
            READ_TIMEOUT,
            TlsConnector::from(client_config(pin)).connect(name, tcp),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "TLS handshake",
            )),
        },
    )
}

/// The DER of the certificate the server presented on `stream`.
pub fn peer_cert(stream: &TlsStream<TcpStream>) -> Vec<u8> {
    stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.as_ref().to_vec())
        .expect("the server presented a certificate")
}

// ── the daemon's identity, on a rig ───────────────────────────────────────────

/// Where a rig keeps its TLS identity (inside its temp dir).
pub fn tls_dir(rig: &Rig) -> PathBuf {
    rig.tmp.path().join("tls")
}

/// Create the rig's identity in its temp dir and hand it to the listener, as
/// `nostromd` does at startup. The listener serves TLS from now on.
pub fn secure(rig: &Rig) -> Identity {
    let loaded = tls::load_or_create(&tls_dir(rig), Utc::now())
        .expect("a TLS identity in the rig's temp dir");
    rig.hub.set_tls(TlsState::new(loaded.identity.clone()));
    loaded.identity
}

// ── WebSockets over TLS ───────────────────────────────────────────────────────

/// Why a TLS WebSocket did not open.
#[derive(Debug)]
pub enum TlsFail {
    /// The TLS handshake failed (or the socket was closed during it).
    Tls(std::io::Error),
    /// TLS was up; the WebSocket handshake failed.
    Ws(tokio_tungstenite::tungstenite::Error),
}

impl TlsFail {
    /// The HTTP status the WebSocket handshake was refused with, if it was.
    pub fn status(&self) -> Option<u16> {
        match self {
            TlsFail::Ws(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                Some(resp.status().as_u16())
            }
            _ => None,
        }
    }
}

fn ws_request(
    scheme: &str,
    port: u16,
    path: &str,
    token: Option<&str>,
    headers: &[(&'static str, &str)],
) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut req = format!("{scheme}://127.0.0.1:{port}{path}")
        .into_client_request()
        .expect("a request");
    if let Some(token) = token {
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    for (name, value) in headers {
        req.headers_mut()
            .insert(*name, HeaderValue::from_str(value).unwrap());
    }
    req
}

/// A WebSocket over TLS pinned to `pin`, with a bearer token if given, nothing
/// sent yet.
#[allow(clippy::result_large_err)] // tungstenite's own error type
pub async fn try_tls_ws(
    port: u16,
    pin: &str,
    token: Option<&str>,
    path: &str,
    headers: &[(&'static str, &str)],
) -> Result<Conn, TlsFail> {
    let ws = try_tls_ws_stream(port, pin, token, path, headers).await?;
    Ok(Conn::from_ws(ws))
}

/// The raw WebSocket stream of [`try_tls_ws`] (for uplink framing).
#[allow(clippy::result_large_err)] // tungstenite's own error type
pub async fn try_tls_ws_stream(
    port: u16,
    pin: &str,
    token: Option<&str>,
    path: &str,
    headers: &[(&'static str, &str)],
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, TlsFail> {
    let stream = tls_stream(port, pin).await.map_err(TlsFail::Tls)?;
    let req = ws_request("wss", port, path, token, headers);
    let (ws, _resp) = tokio::time::timeout(
        READ_TIMEOUT,
        tokio_tungstenite::client_async(req, MaybeTlsStream::Rustls(stream)),
    )
    .await
    .expect("the WebSocket handshake over TLS answered in time")
    .map_err(TlsFail::Ws)?;
    Ok(ws)
}

/// A TLS WebSocket that must open.
pub async fn tls_ws(port: u16, pin: &str, token: Option<&str>) -> Conn {
    try_tls_ws(port, pin, token, "/", &[])
        .await
        .unwrap_or_else(|e| panic!("the TLS WebSocket did not open: {e:?}"))
}

/// A paired device over TLS: Hello, Welcome, Subscribe and a sync done.
pub async fn tls_device(rig: &Rig, pin: &str, token: &str, topics: Vec<Topic>) -> Conn {
    let mut conn = tls_ws(rig.ws_port, pin, Some(token)).await;
    conn.handshake(&[], topics, false).await;
    conn
}

/// Hello on a pairing-only socket, and its Welcome.
pub async fn pairing_hello(conn: &mut Conn) -> Vec<String> {
    conn.send(&Conn::hello(&[], false)).await;
    match conn
        .next_matching("the pairing socket's Welcome", |m| {
            matches!(m, ServerMsg::Welcome { .. })
        })
        .await
    {
        ServerMsg::Welcome { features, .. } => features,
        _ => unreachable!(),
    }
}

/// Whether a connection that carried a token is admitted: `Ok` on a Welcome
/// after Hello, `Err(reason)` on an `Unauthorized`.
pub async fn admitted(mut conn: Conn) -> Result<Conn, String> {
    // The daemon may already have refused and closed: the send may fail.
    let _ = conn
        .try_send_text(serde_json::to_string(&Conn::hello(&[], false)).unwrap())
        .await;
    match conn
        .next_matching("a Welcome or an Unauthorized", |m| {
            matches!(
                m,
                ServerMsg::Welcome { .. } | ServerMsg::Unauthorized { .. }
            )
        })
        .await
    {
        ServerMsg::Welcome { .. } => Ok(conn),
        ServerMsg::Unauthorized { reason } => Err(reason),
        _ => unreachable!(),
    }
}

/// [`admitted`] for `token` over plaintext.
pub async fn plain_token_outcome(port: u16, token: &str) -> Result<(), String> {
    admitted(Conn::ws(port, Some(token)).await)
        .await
        .map(|_| ())
}

/// [`admitted`] for `token` over TLS.
pub async fn tls_token_outcome(port: u16, pin: &str, token: &str) -> Result<(), String> {
    admitted(tls_ws(port, pin, Some(token)).await)
        .await
        .map(|_| ())
}

// ── the device's own verbs ────────────────────────────────────────────────────

/// `DeviceRotateToken` on `conn` carrying `code` (and `proof`, which only a
/// device that holds an Act grant needs), and the frame that answers it
/// (`DeviceTokenRotated` or `DeviceAdminError`).
pub async fn rotate_on(conn: &mut Conn, code: &str, proof: Option<&str>) -> ServerMsg {
    rotate_with_id(conn, &request_id(), code, proof).await
}

/// [`rotate_on`] under a request id the caller chose (a proof signs it).
pub async fn rotate_with_id(
    conn: &mut Conn,
    rid: &str,
    code: &str,
    proof: Option<&str>,
) -> ServerMsg {
    let rid = rid.to_string();
    conn.send(&ClientMsg::DeviceRotateToken {
        request_id: rid.clone(),
        code: code.to_string(),
        proof: proof.map(str::to_string),
    })
    .await;
    conn.next_matching("the answer to DeviceRotateToken", move |m| {
        matches!(
            m,
            ServerMsg::DeviceTokenRotated { request_id, .. }
                | ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid
        )
    })
    .await
}

/// The bytes an Act device signs to rotate, written here from the wire
/// contract (never from the daemon's `rotate_bytes`).
pub fn rotate_message(device_id: &str, request_id: &str, server_pin: &str) -> Vec<u8> {
    format!("nostromo-rotate/1\n{device_id}\n{request_id}\n{server_pin}").into_bytes()
}

/// [`rotate_on`] by an Act device: a fresh request id and the proof `key`
/// makes for it.
pub async fn rotate_signed(
    conn: &mut Conn,
    key: &super::watch::DeviceKey,
    device_id: &str,
    server_pin: &str,
    code: &str,
) -> ServerMsg {
    let rid = request_id();
    let proof = key.sign(&rotate_message(device_id, &rid, server_pin));
    rotate_with_id(conn, &rid, code, Some(proof.as_str())).await
}

/// The new token of a `DeviceTokenRotated` (panics on anything else).
pub fn new_token(answer: ServerMsg) -> String {
    match answer {
        ServerMsg::DeviceTokenRotated { token, .. } => token.0,
        other => panic!("expected device_token_rotated, got {other:?}"),
    }
}

/// The reason of a `DeviceAdminError` (panics on anything else).
pub fn admin_error_reason(answer: ServerMsg) -> String {
    match answer {
        ServerMsg::DeviceAdminError { reason, .. } => reason,
        other => panic!("expected device_admin_error, got {other:?}"),
    }
}

// ── the admin's side ──────────────────────────────────────────────────────────

/// An open pairing as the admin client was told about it, with the new fields.
#[derive(Debug, Clone)]
pub struct KeyedPairing {
    pub pairing_id: String,
    pub code: String,
    pub server_url: String,
    pub server_fingerprint: Option<String>,
    /// The `device_pairing` frame as the daemon sent it.
    pub raw: Value,
}

/// `DevicePairStart` from `admin` (a phone pairing, or a satellite enrolment
/// when `satellite` names a host).
pub async fn pair_start_keyed(admin: &mut Conn, satellite: Option<&str>) -> KeyedPairing {
    let rid = request_id();
    admin
        .send(&ClientMsg::DevicePairStart {
            request_id: rid.clone(),
            name_hint: None,
            satellite: satellite.map(str::to_string),
            admin: None,
            egress: None,
            origin: None,
        })
        .await;
    let want = rid.clone();
    let reply = admin
        .next_matching(
            "DevicePairing",
            move |m| matches!(m, ServerMsg::DevicePairing { request_id, .. } if *request_id == want),
        )
        .await;
    let raw = admin
        .raw
        .iter()
        .rev()
        .map(|r| serde_json::from_str::<Value>(r).unwrap())
        .find(|v| v["type"] == "device_pairing" && v["request_id"] == rid.as_str())
        .expect("the raw device_pairing frame");
    match reply {
        ServerMsg::DevicePairing {
            pairing_id,
            code,
            server_url,
            server_fingerprint,
            ..
        } => KeyedPairing {
            pairing_id,
            code,
            server_url,
            server_fingerprint,
            raw,
        },
        _ => unreachable!(),
    }
}

/// The query of a `nostromo://pair?…` link, as `(key, value)` pairs in order.
pub fn link_query(url: &str) -> Vec<(String, String)> {
    let (scheme_host, query) = url.split_once('?').expect("a query");
    assert_eq!(scheme_host, "nostromo://pair", "{url}");
    query
        .split('&')
        .map(|kv| {
            let (k, v) = kv.split_once('=').expect("key=value");
            (k.to_string(), v.to_string())
        })
        .collect()
}

pub fn link_param(url: &str, key: &str) -> Option<String> {
    link_query(url)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

// ── raw requests, plain and TLS ───────────────────────────────────────────────

/// A WebSocket upgrade request, byte for byte, with a bearer token if given.
pub fn upgrade_request(token: Option<&str>) -> Vec<u8> {
    let mut head = String::from(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
    );
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    head.push_str("\r\n");
    head.into_bytes()
}

/// Read `stream` until the peer closes it (or `within` passes); a reset or an
/// unclean TLS close after data keeps the data. What was read, and whether the
/// peer closed.
pub async fn read_to_close<S: tokio::io::AsyncRead + Unpin>(
    stream: &mut S,
    within: Duration,
) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return (out, true),
            Ok(Ok(n)) => out.extend_from_slice(&chunk[..n]),
            Err(_) => return (out, false),
        }
    }
}

/// Send exactly `bytes` over plaintext and read everything until the close.
pub async fn plain_exchange_raw(port: u16, bytes: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let _ = stream.write_all(bytes).await;
    let (raw, closed) = read_to_close(&mut stream, READ_TIMEOUT).await;
    assert!(closed, "the connection stayed open after the answer");
    raw
}

/// Send exactly `bytes` over a TLS connection pinned to `pin` and read
/// everything until the close.
pub async fn tls_exchange_raw(port: u16, pin: &str, bytes: &[u8]) -> Vec<u8> {
    let mut stream = tls_stream(port, pin)
        .await
        .unwrap_or_else(|e| panic!("the TLS handshake failed: {e}"));
    let _ = stream.write_all(bytes).await;
    let _ = stream.flush().await;
    let (raw, closed) = read_to_close(&mut stream, READ_TIMEOUT).await;
    assert!(closed, "the TLS connection stayed open after the answer");
    raw
}

/// [`tls_exchange_raw`], parsed as an HTTP response.
pub async fn tls_exchange(port: u16, pin: &str, bytes: &[u8]) -> Http {
    parse_response(tls_exchange_raw(port, pin, bytes).await)
}

// ── a satellite on the uplink, over TLS or plaintext ──────────────────────────

pub struct UplinkSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub name: String,
    /// Every frame read, as JSON.
    pub seen: Vec<Value>,
}

/// Enrol `name` as a satellite in `rig`'s registry, as a plaintext enrolment
/// at admin level `revoke_only` (what every satellite was until now):
/// `(device_id, token)`.
pub fn enrol_satellite(rig: &Rig, name: &str, egress: Egress) -> (String, String) {
    enrol_satellite_as(rig, name, egress, SatelliteAdmin::RevokeOnly, false)
}

/// [`enrol_satellite`] at admin level `admin`; `secure` says the enrolment
/// happened over TLS (the record's token is `token_secured`).
pub fn enrol_satellite_as(
    rig: &Rig,
    name: &str,
    egress: Egress,
    admin: SatelliteAdmin,
    secure: bool,
) -> (String, String) {
    let r = rig
        .registry
        .redeem_with_transport(
            name,
            DeviceKind::Satellite,
            Some(admin),
            Some(egress),
            None,
            secure,
        )
        .expect("a satellite record");
    (r.device_id, r.token)
}

impl UplinkSat {
    /// Connect as satellite `name` with `token` (over TLS pinned to `pin`, or
    /// plaintext when `pin` is `None`), say Hello with the satellite role,
    /// take the Welcome, subscribe to devices and wait to be admitted.
    pub async fn connect(
        rig: &Rig,
        pin: Option<&str>,
        name: &str,
        egress: Egress,
        token: &str,
    ) -> UplinkSat {
        let ws = match pin {
            Some(pin) => try_tls_ws_stream(rig.ws_port, pin, Some(token), "/", &[])
                .await
                .unwrap_or_else(|e| panic!("the satellite's TLS upgrade failed: {e:?}")),
            None => {
                let req = ws_request("ws", rig.ws_port, "/", Some(token), &[]);
                tokio_tungstenite::connect_async(req)
                    .await
                    .expect("the satellite's upgrade")
                    .0
            }
        };
        let mut sat = UplinkSat {
            ws,
            name: name.to_string(),
            seen: Vec::new(),
        };
        sat.send(&UplinkFrame::Client {
            msg: ClientMsg::Hello {
                capabilities: vec![],
                client_id: format!("tls-sat-{name}"),
                protocol_version: PROTOCOL_VERSION,
                client_kind: None,
                client_build: None,
                role: Some(HelloRole::Satellite {
                    host: name.to_string(),
                    egress,
                }),
            },
        })
        .await;
        sat.next("the satellite's Welcome", |f| f["msg"]["type"] == "welcome")
            .await;
        sat.send(&UplinkFrame::Client {
            msg: Conn::subscribe(vec![Topic::Devices]),
        })
        .await;
        let host = name.to_string();
        Rig::wait_until("the satellite to be admitted", || {
            rig.hub.router().is_connected(&host)
        })
        .await;
        sat
    }

    pub async fn send(&mut self, frame: &UplinkFrame) {
        self.ws
            .send(Message::Text(serde_json::to_string(frame).unwrap()))
            .await
            .expect("send an uplink frame");
    }

    /// Publish a broadcast frame, as a satellite does.
    pub async fn publish(&mut self, msg: ServerMsg) {
        self.send(&UplinkFrame::Publish { msg }).await;
    }

    /// The satellite's own verb, and the `server` frame that answers it.
    pub async fn rotate(&mut self, code: &str, proof: Option<&str>) -> Value {
        let rid = request_id();
        self.send(&UplinkFrame::Client {
            msg: ClientMsg::DeviceRotateToken {
                request_id: rid.clone(),
                code: code.to_string(),
                proof: proof.map(str::to_string),
            },
        })
        .await;
        let frame = self
            .next("the answer to the satellite's rotate", move |f| {
                f["uplink"] == "server" && f["msg"]["request_id"] == rid.as_str()
            })
            .await;
        frame["msg"].clone()
    }

    /// Ask the primary for a **phone** pairing code, as a Mac relaying one for
    /// a local client does (the satellite needs admin level `full`): the
    /// `server` frame that answers it.
    pub async fn pair_start(&mut self) -> Value {
        self.pair_start_for(None).await
    }

    /// `DevicePairStart` with `satellite` set: an enrolment code, which an
    /// uplink may never ask for (answered `not_permitted`).
    pub async fn pair_start_for(&mut self, satellite: Option<&str>) -> Value {
        let rid = request_id();
        self.send(&UplinkFrame::Client {
            msg: ClientMsg::DevicePairStart {
                request_id: rid.clone(),
                name_hint: None,
                satellite: satellite.map(str::to_string),
                admin: None,
                egress: None,
                origin: Some("local-client".to_string()),
            },
        })
        .await;
        let frame = self
            .next("the answer to the satellite's pair start", move |f| {
                f["uplink"] == "server" && f["msg"]["request_id"] == rid.as_str()
            })
            .await;
        frame["msg"].clone()
    }

    /// The `device_pair_outcome` the primary sends for `pairing_id`.
    pub async fn outcome_of(&mut self, pairing_id: &str) -> Value {
        let id = pairing_id.to_string();
        let frame = self
            .next("a pairing outcome", move |f| {
                f["uplink"] == "server"
                    && f["msg"]["type"] == "device_pair_outcome"
                    && f["msg"]["pairing_id"] == id.as_str()
            })
            .await;
        frame["msg"].clone()
    }

    pub async fn next(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let item = tokio::time::timeout(READ_TIMEOUT, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
            match item {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    self.seen.push(v.clone());
                    if pred(&v) {
                        return v;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the satellite's socket ended waiting for {what}: {other:?}"),
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

// ── key material, for the privacy checks ──────────────────────────────────────

/// The DER inside a PEM file (every line between the armour lines).
pub fn pem_body_der(pem: &str) -> Vec<u8> {
    let b64: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .expect("a PEM body")
}

/// Every way the key's bytes could show up in text: standard and url-safe
/// base64 of the PKCS#8 DER (padded or not), lower-case hex, and the middle 40
/// characters of each (a partial leak).
pub fn key_leak_needles(key_pem: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE};
    let der = pem_body_der(key_pem);
    let mut whole = vec![
        STANDARD.encode(&der),
        STANDARD_NO_PAD.encode(&der),
        URL_SAFE.encode(&der),
        URL_SAFE_NO_PAD.encode(&der),
        hex(&der),
    ];
    let middles: Vec<String> = whole
        .iter()
        .map(|s| {
            let mid = s.len() / 2;
            s[mid - 20..mid + 20].to_string()
        })
        .collect();
    whole.extend(middles);
    whole
}

/// Panics naming the first needle found in `text`.
pub fn assert_no_key_material(text: &str, key_pem: &str, what: &str) {
    assert!(!text.contains("-----BEGIN"), "{what} holds a PEM header");
    assert!(!text.contains("PRIVATE KEY"), "{what} names a private key");
    for needle in key_leak_needles(key_pem) {
        assert!(
            !text.contains(&needle),
            "{what} holds key bytes ({} chars of them)",
            needle.len()
        );
    }
}
