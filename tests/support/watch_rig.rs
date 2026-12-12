//! Shared by the Apple Watch tests (`tests/watch_*.rs`), included after
//! `#[path = "support/ws_rig.rs"] mod rig;` as `#[path = "support/watch_rig.rs"] mod watch;`.
//!
//! What a watch and the phone that pairs it do, written from the wire contract
//! (`docs/device-watch.md`) and not from the daemon's code:
//!
//! * an Act phone: a P-256 key the registry grants Act to, and the signed
//!   `device_act_pair_watch` verb (`"nostromo-act/1\n{kind}\n{device}\n{host}\n
//!   {tag}\n{action_id}\n{created_at_ms}\n{body_sha256}"`, kind `pair_watch`,
//!   host and tag empty, body = the nonce string);
//! * plain HTTP/1.1 over a raw TCP socket, so a test can send exactly the bytes
//!   it means to (a head with no length, a chunked body, a stalled request);
//! * a raw satellite that publishes frames to the primary, to give a snapshot
//!   something to carry.

#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::protocol::{ClientMsg, HelloRole, ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::uplink_wire::UplinkFrame;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::rig::*;

// ── an Act phone ──────────────────────────────────────────────────────────────

pub struct DeviceKey {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl DeviceKey {
    pub fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self { pair, rng }
    }

    pub fn public_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref())
    }

    pub fn key_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.pair.public_key().as_ref()))[..16].to_string()
    }

    pub fn sign(&self, msg: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, msg).unwrap().as_ref())
    }
}

/// The bytes a device signs for one action.
pub fn canonical(
    kind: &str,
    device_id: &str,
    host: &str,
    tag: &str,
    action_id: &str,
    created_at_ms: u64,
    body: &[u8],
) -> Vec<u8> {
    format!(
        "nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body))
    )
    .into_bytes()
}

pub fn fresh_action_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 16 random bytes, base64url: the smallest nonce a phone may send.
pub fn fresh_nonce() -> String {
    URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A phone that holds Act (its key was confirmed against a real raise).
pub struct ActPhone {
    pub minted: Minted,
    pub key: DeviceKey,
}

impl ActPhone {
    /// The signed proof for `nonce`, as this phone would send it.
    pub fn proof(&self, nonce: &str, action_id: &str, created_at_ms: u64) -> ActProof {
        self.proof_signed_by(&self.key, nonce, action_id, created_at_ms)
    }

    pub fn proof_signed_by(
        &self,
        key: &DeviceKey,
        nonce: &str,
        action_id: &str,
        created_at_ms: u64,
    ) -> ActProof {
        ActProof {
            action_id: action_id.to_string(),
            created_at_ms,
            sig: key.sign(&canonical(
                "pair_watch",
                &self.minted.device_id,
                "",
                "",
                action_id,
                created_at_ms,
                nonce.as_bytes(),
            )),
        }
    }

    pub fn msg(&self, nonce: &str, proof: ActProof) -> ClientMsg {
        ClientMsg::DeviceActPairWatch {
            nonce: nonce.to_string(),
            proof,
        }
    }

    /// A good request made now under a new action id.
    pub fn request(&self) -> (ClientMsg, String) {
        let id = fresh_action_id();
        let nonce = fresh_nonce();
        let proof = self.proof(&nonce, &id, now_ms());
        (self.msg(&nonce, proof), id)
    }
}

/// Mint a phone and take it to Act: a real raise, confirmed with a fresh key.
pub fn act_phone(rig: &Rig, name: &str) -> ActPhone {
    let minted = rig.mint_device(name);
    let key = DeviceKey::new();
    grant_act_in_registry(rig, &minted.device_id, &key);
    ActPhone { minted, key }
}

pub fn grant_act_in_registry(rig: &Rig, device_id: &str, key: &DeviceKey) {
    let now = std::time::Instant::now();
    let (id, raise) = rig.registry.raise_act(device_id, now).expect("a raise");
    let sig = key.sign(
        format!(
            "nostromo-act-grant/1\n{id}\n{}\n{}\n{}",
            raise.grant_id,
            raise.challenge,
            key.key_id()
        )
        .as_bytes(),
    );
    rig.registry
        .confirm_act(&id, &raise.grant_id, &key.public_b64(), &sig, now)
        .expect("Act confirmed");
}

/// A watch record, straight in the registry (set-up for tests that are about
/// the HTTP path and not about pairing).
pub fn mint_watch(rig: &Rig, name: &str) -> Minted {
    let r = rig
        .registry
        .redeem(name, DeviceKind::Watch, None, None)
        .expect("a watch record");
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

/// What a phone is told for a request: the code, or why not.
pub enum Answer {
    Code(Code),
    Refused(ActRefusal),
}

#[derive(Debug, Clone)]
pub struct Code {
    pub code: String,
    pub request_id: String,
    pub expires_at_ms: u64,
    pub addresses: Vec<String>,
    pub port: u16,
}

/// Send `msg` (whose action id is `action_id`) and read the one answer.
pub async fn ask(conn: &mut Conn, msg: &ClientMsg, action_id: &str) -> Answer {
    conn.send(msg).await;
    let id = action_id.to_string();
    let answer = conn
        .next_matching("the answer to the watch pairing request", move |m| {
            matches!(m, ServerMsg::DeviceWatchPairing { request_id, .. } if *request_id == id)
                || matches!(m, ServerMsg::DeviceActResult { action_id, .. } if *action_id == id)
        })
        .await;
    match answer {
        ServerMsg::DeviceWatchPairing {
            request_id,
            code,
            expires_at_ms,
            addresses,
            port,
            ..
        } => Answer::Code(Code {
            code,
            request_id,
            expires_at_ms,
            addresses,
            port,
        }),
        ServerMsg::DeviceActResult { state, reason, .. } => {
            assert_eq!(state, ActState::Refused, "a result that is not a refusal");
            Answer::Refused(reason.expect("a refusal names its reason"))
        }
        _ => unreachable!(),
    }
}

/// A good request, answered with a code (panics when refused).
pub async fn get_code(conn: &mut Conn, phone: &ActPhone) -> Code {
    let (msg, id) = phone.request();
    match ask(conn, &msg, &id).await {
        Answer::Code(code) => code,
        Answer::Refused(reason) => panic!("the request was refused: {reason:?}"),
    }
}

/// `msg` is refused, and for which reason.
pub async fn refusal_of(conn: &mut Conn, msg: &ClientMsg, action_id: &str) -> ActRefusal {
    match ask(conn, msg, action_id).await {
        Answer::Refused(reason) => reason,
        Answer::Code(code) => panic!("a code was issued: {code:?}"),
    }
}

// ── plain HTTP over a raw socket ──────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Http {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub raw: Vec<u8>,
}

impl Http {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("a JSON body ({e}): {}", String::from_utf8_lossy(&self.raw)))
    }

    pub fn error(&self) -> String {
        self.json()["error"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw).into_owned()
    }
}

pub fn parse_response(raw: Vec<u8>) -> Http {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| {
            panic!(
                "no HTTP response head in {:?}",
                String::from_utf8_lossy(&raw)
            )
        });
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("a status line: {status_line:?}"));
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect();
    let body = raw[end + 4..].to_vec();
    Http {
        status,
        headers,
        body,
        raw,
    }
}

/// Read until the peer closes (or `within` passes). A reset after data keeps the
/// data. Returns what was read and whether the peer closed.
pub async fn read_until_close(stream: &mut TcpStream, within: Duration) -> (Vec<u8>, bool) {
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

/// Send exactly `bytes` and read the whole answer.
pub async fn exchange(port: u16, bytes: &[u8]) -> Http {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    // The peer may answer and close before it has read all of a large request.
    let _ = stream.write_all(bytes).await;
    let (raw, closed) = read_until_close(&mut stream, READ_TIMEOUT).await;
    assert!(closed, "the connection stayed open after the answer");
    parse_response(raw)
}

/// Like [`exchange`], but the bytes of the answer, whatever they are (an empty
/// answer is a connection cut with no response).
pub async fn exchange_raw(port: u16, bytes: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let _ = stream.write_all(bytes).await;
    read_until_close(&mut stream, READ_TIMEOUT).await.0
}

/// A well-formed request: `Host`, a JSON `Content-Type`, the right
/// `Content-Length`, and `Authorization: Bearer <token>` when given.
pub fn post(path: &str, token: Option<&str>, body: &str) -> Vec<u8> {
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    head.push_str("\r\n");
    head.push_str(body);
    head.into_bytes()
}

/// A request with exactly the lines given (nothing is added but the request
/// line and the blank line), then `body`.
pub fn request_with(method: &str, path: &str, lines: &[&str], body: &str) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    for line in lines {
        head.push_str(line);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.push_str(body);
    head.into_bytes()
}

pub async fn http_pair(port: u16, code: &str, name: &str) -> Http {
    let body = json!({"code": code, "name": name}).to_string();
    exchange(port, &post("/v1/watch/pair", None, &body)).await
}

pub async fn http_snapshot(port: u16, token: &str) -> Http {
    exchange(port, &post("/v1/watch/snapshot", Some(token), "{}")).await
}

/// A snapshot that must have been served: its frames.
pub async fn snapshot_frames(port: u16, token: &str) -> Vec<Value> {
    let resp = http_snapshot(port, token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    resp.json()["frames"]
        .as_array()
        .unwrap_or_else(|| panic!("frames: {}", resp.text()))
        .clone()
}

pub fn types_of(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .map(|f| f["type"].as_str().unwrap_or("?").to_string())
        .collect()
}

// ── what a phone's own connect replay carries ─────────────────────────────────

/// The frames a phone is sent when it connects the way the Kit store does (Hello,
/// a Subscribe to every topic that renders decisions, the focus and session list
/// requests), as JSON, in arrival order.
pub async fn phone_connect_replay(rig: &Rig, token: &str) -> Vec<Value> {
    let mut conn = Conn::ws(rig.ws_port, Some(token)).await;
    conn.send(&Conn::hello(&[], false)).await;
    conn.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    let mut sub = Conn::subscribe(vec![]);
    if let ClientMsg::Subscribe {
        renders_decisions, ..
    } = &mut sub
    {
        *renders_decisions = true;
    }
    conn.send(&sub).await;
    conn.send(&ClientMsg::FocusList { host: None }).await;
    conn.send(&ClientMsg::SessionList { host: None }).await;
    conn.sync().await;
    // The replies to the two list requests are targeted; they may land after the
    // Pong's own reply is queued, so ask once more and wait for the second Pong.
    conn.sync().await;
    conn.raw
        .iter()
        .map(|r| serde_json::from_str(r).expect("a JSON frame"))
        .collect()
}

// ── a raw satellite that publishes ────────────────────────────────────────────

pub struct RawSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub name: String,
}

impl RawSat {
    /// Enrol `name` on `primary` and connect as it.
    pub async fn connect(primary: &Rig, name: &str, egress: Egress) -> RawSat {
        let r = primary
            .registry
            .redeem_with_egress(
                name,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::RevokeOnly),
                Some(egress),
                None,
            )
            .expect("a satellite record");
        let mut req = format!("ws://127.0.0.1:{}", primary.ws_port)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", r.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the upgrade");
        let mut sat = RawSat {
            ws,
            name: name.to_string(),
        };
        sat.send(&UplinkFrame::Client {
            msg: ClientMsg::Hello {
                capabilities: vec![],
                client_id: format!("raw-{name}"),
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
        sat.next("the Welcome", |f| f["msg"]["type"] == "welcome")
            .await;
        sat.send(&UplinkFrame::Client {
            msg: Conn::subscribe(vec![Topic::Devices]),
        })
        .await;
        let host = name.to_string();
        Rig::wait_until("the raw satellite to be admitted", || {
            primary.hub.router().is_connected(&host)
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

    async fn next(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let item = tokio::time::timeout(READ_TIMEOUT, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
            match item {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if pred(&v) {
                        return v;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the satellite's socket ended waiting for {what}: {other:?}"),
            }
        }
    }
}

/// A `FocusMeta` for a frame a satellite publishes or a primary lists.
pub fn focus(
    tag: &str,
    label: Option<&str>,
    path: Option<&str>,
) -> nostromo::ipc::protocol::FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": format!("agent for {tag}"), "agent_name": "cody",
        "is_built_in": false, "label": label, "project_path": path,
    }))
    .unwrap()
}

// ── what the primary itself holds: its Mother jobs and its held approvals ─────

/// A session's stdin that records nothing: a held approval is only ever held.
struct PrimarySink;

impl nostromo::approvals::broker::SessionSink for PrimarySink {
    fn live(&self) -> bool {
        true
    }

    fn respond(&self, _cli_request_id: &str, _response: &Value) -> std::io::Result<()> {
        Ok(())
    }
}

/// tmux as the guard sees it: nothing.
struct PrimaryNoTmux;

impl nostromo::approvals::guard::PaneProbe for PrimaryNoTmux {
    fn pane(
        &self,
        _socket: &nostromo::approvals::guard::TmuxSocket,
        _target: &str,
    ) -> Result<Option<nostromo::approvals::guard::PaneInfo>, nostromo::approvals::guard::ProbeError>
    {
        Ok(None)
    }

    fn all_panes(
        &self,
        _socket: &nostromo::approvals::guard::TmuxSocket,
    ) -> Result<Vec<nostromo::approvals::guard::PaneInfo>, nostromo::approvals::guard::ProbeError>
    {
        Ok(Vec::new())
    }

    fn subtree_args(
        &self,
        _pid: u32,
    ) -> Result<Vec<String>, nostromo::approvals::guard::ProbeError> {
        Ok(Vec::new())
    }

    fn servers(
        &self,
        _extra_dirs: &[std::path::PathBuf],
    ) -> Result<Vec<nostromo::approvals::guard::TmuxSocket>, nostromo::approvals::guard::ProbeError>
    {
        Ok(vec![nostromo::approvals::guard::TmuxSocket::Default])
    }
}

struct PrimaryNoRules;

impl nostromo::approvals::request::SettingsSource for PrimaryNoRules {
    fn ask_rules(
        &self,
        _cwd: Option<&std::path::Path>,
    ) -> Vec<nostromo::approvals::request::AskRule> {
        Vec::new()
    }
}

/// The primary's own job list (what the 2 s poller feeds) and its approval
/// broker (with a Mac app that renders approvals "connected", so a request is
/// held for a human), wired into a [`Rig`] the way `nostromd` wires them.
pub struct PrimaryState {
    pub feed: nostromo::mother::JobsFeed,
    pub broker: nostromo::approvals::broker::ApprovalBroker,
    generations: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    next_tool_use: std::sync::atomic::AtomicU64,
    _dir: tempfile::TempDir,
}

impl PrimaryState {
    pub fn wire(rig: &Rig) -> Self {
        use nostromo::approvals::audit::AuditLog;
        use nostromo::approvals::broker::{ApprovalBroker, BrokerParts};
        let dir = tempfile::tempdir().expect("a tempdir");
        let broker = ApprovalBroker::new(
            AuditLog::open(&dir.path().join("approvals")).expect("an audit log"),
            BrokerParts {
                probe: std::sync::Arc::new(|| Box::new(PrimaryNoTmux)),
                settings: std::sync::Arc::new(PrimaryNoRules),
                ..BrokerParts::system()
            },
        );
        broker.configure_broadcast(rig.server.tx.clone());
        // A verified Mac app that renders approvals is connected.
        broker.app_connected("the-mac-app");
        broker.presenter_connected("the-mac-app");
        let feed = nostromo::mother::JobsFeed::new();
        {
            let mut mgr = rig.session_mgr.lock().unwrap();
            mgr.configure_approvals(broker.clone());
            mgr.configure_jobs_feed(feed.clone());
        }
        PrimaryState {
            feed,
            broker,
            generations: Default::default(),
            next_tool_use: std::sync::atomic::AtomicU64::new(1),
            _dir: dir,
        }
    }

    /// The poller's step: register work-derived jobs, publish the list to the
    /// feed, and broadcast what readers see (jobs annotated), to every client.
    pub fn publish_jobs(&self, rig: &Rig, jobs: Vec<nostromo::mother::MotherJob>) {
        rig.session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .note_jobs(&jobs);
        let published = self.feed.publish_jobs(jobs);
        let _ = rig.server.tx.send(ServerMsg::MotherJobs {
            jobs: published,
            host: None,
        });
    }

    /// The session `tag` asks to run `command` and the request is held for a
    /// human. Returns once the broker holds it.
    pub async fn hold(&self, tag: &str, command: &str) {
        use nostromo::approvals::broker::{Incoming, SessionInfo};
        let generation = *self
            .generations
            .lock()
            .unwrap()
            .entry(tag.to_string())
            .or_insert_with(|| {
                self.broker.register_session(
                    SessionInfo {
                        tag: tag.to_string(),
                        agent: "cody".to_string(),
                        session_id: Some(format!("sid-{tag}")),
                        cwd: Some(std::path::PathBuf::from("/work/proj")),
                        guarded: true,
                    },
                    std::sync::Arc::new(PrimarySink),
                )
            });
        let held_before = self.held_on(tag);
        let n = self
            .next_tool_use
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let accepted = self.broker.submit(Incoming::Request {
            tag: tag.to_string(),
            generation,
            cli_request_id: format!("cli-{n}"),
            value: json!({
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "display_name": "Bash",
                "input": { "command": command, "description": "d" },
                "description": "d",
                "decision_reason_type": "rule",
                "tool_use_id": format!("toolu_{n}"),
            }),
        });
        assert!(accepted.is_ok(), "the broker took the request");
        let (broker, tag_owned) = (self.broker.clone(), tag.to_string());
        Rig::wait_until("the request to be held for a human", move || {
            broker
                .held_counts()
                .iter()
                .find(|(t, _)| *t == tag_owned)
                .is_some_and(|(_, n)| *n > held_before)
        })
        .await;
    }

    /// How many requests the broker holds for `tag` right now.
    pub fn held_on(&self, tag: &str) -> u32 {
        self.broker
            .held_counts()
            .into_iter()
            .find(|(t, _)| t == tag)
            .map(|(_, n)| n)
            .unwrap_or(0)
    }
}

/// A Mother job that waits for the operator.
pub fn awaiting_job(id: &str, title: &str) -> nostromo::mother::MotherJob {
    serde_json::from_value(json!({
        "id": id, "state": "awaiting", "title": title, "activity": "gate_hold",
    }))
    .expect("a MotherJob")
}

/// A phone that is connected (the way the Kit store connects) and keeps
/// everything it is sent, so what it holds after some live changes is its
/// connect replay together with what it was told as it happened.
pub async fn live_phone(rig: &Rig, token: &str) -> Conn {
    let mut conn = Conn::ws(rig.ws_port, Some(token)).await;
    conn.send(&Conn::hello(&[], false)).await;
    conn.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    let mut sub = Conn::subscribe(vec![]);
    if let ClientMsg::Subscribe {
        renders_decisions, ..
    } = &mut sub
    {
        *renders_decisions = true;
    }
    conn.send(&sub).await;
    conn.send(&ClientMsg::FocusList { host: None }).await;
    conn.send(&ClientMsg::SessionList { host: None }).await;
    conn.sync().await;
    conn.sync().await;
    conn
}

/// Read until `done(frames so far)` holds (everything a connection has been
/// sent, as JSON): the live frames of a change have arrived.
pub async fn read_until(
    conn: &mut Conn,
    what: &str,
    done: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let start = std::time::Instant::now();
    loop {
        conn.sync().await;
        let frames: Vec<Value> = conn
            .raw
            .iter()
            .map(|r| serde_json::from_str(r).expect("a JSON frame"))
            .collect();
        if done(&frames) {
            return frames;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "timed out waiting for {what}; got {frames:#?}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
