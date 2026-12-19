//! The device **Act tier grant** (slice 1), from outside the daemon.
//!
//! A phone is raised to Act in three steps: a human raises it on the primary
//! (nothing changes yet), the phone proves it holds a device key by signing the
//! grant, and each personal satellite's own human accepts the device, pinning
//! that key. These tests drive the real primary (the ws rig) and real
//! satellites (`bind_uplink`) over their sockets, a hand-written primary where
//! a real one would never misbehave, and hand-written satellite sockets where a
//! real satellite would never send what the test needs. Signatures are made
//! with `ring`, the way a phone's key would, and the contract's arithmetic (key
//! id, fingerprint, grant bytes) is written out here independently of the
//! daemon.
//!
//! Every wait is on a frame or a condition; the only clock is the short raise
//! lifetime the lapse tests ask the registry for.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::act::{
    AcceptedDevice, AcceptedDeviceView, ActAlert, ActRosterEntry, ActRosterEntryView, ActTier,
    ActTierChange,
};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::device_hub::{Dispatched, SenderGuard};
use nostromo::ipc::devices::{DeviceKind, DeviceSummary, Egress, RevokedBy, SatelliteAdmin};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{ClientMsg, HelloRole, ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

// ── a satellite (modelled on uplink_roundtrip.rs) ─────────────────────────────

struct Sat {
    server: Server,
    socket: PathBuf,
    tmp: TempDir,
}

fn setup_for(
    name: &str,
    url: String,
    token_path: PathBuf,
    egress: Egress,
    local: SatelliteAdmin,
) -> SatelliteSetup {
    SatelliteSetup {
        host: name.to_string(),
        uplink: UplinkConfig {
            share_pictures: true,
            url,
            token_path,
            egress,
            phi_repos: vec![],
            phi_repos_exempt: vec![],
            publish_topics: None,
            device_admin: local,
            share_transcripts: true,
            pin: None,
        },
        phi_repos: vec!["admin-portal".into(), "referral-monitor".into()],
    }
}

/// A satellite dialing `url`; `prepare` sees where its tag key (and so its
/// acceptance file) will live before the daemon starts.
fn start_with_key(
    url: String,
    token: &str,
    name: &str,
    egress: Egress,
    local: SatelliteAdmin,
    prepare: impl FnOnce(&Path),
) -> Sat {
    let tmp = TempDir::new().unwrap();
    prepare(&tmp.path().join("tag-key"));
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
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, token).unwrap();
    server.bind_uplink(
        setup_for(name, url, token_path, egress, local),
        tmp.path().join("tag-key"),
        session_mgr,
        perri,
        decisions,
    );
    Sat {
        server,
        socket,
        tmp,
    }
}

fn start(url: String, token: &str, name: &str, egress: Egress, local: SatelliteAdmin) -> Sat {
    start_with_key(url, token, name, egress, local, |_| {})
}

/// Enrol `name` on the primary and start a satellite dialing it.
async fn join(
    primary: &Rig,
    name: &str,
    egress: Egress,
    record_admin: SatelliteAdmin,
    local: SatelliteAdmin,
) -> Sat {
    let r = primary
        .registry
        .redeem_with_egress(
            name,
            DeviceKind::Satellite,
            Some(record_admin),
            Some(egress),
            None,
        )
        .expect("a satellite record");
    let sat = start(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        local,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    sat
}

/// Where a satellite keeps its acceptances (beside its tag key).
fn acceptance_file(sat: &Sat) -> PathBuf {
    sat.tmp.path().join("device-acceptances.json")
}

// ── a device's key, and the contract's arithmetic ─────────────────────────────

/// A software P-256 key standing in for the phone's Secure Enclave.
struct DeviceKey {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl DeviceKey {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self { pair, rng }
    }

    fn public_bytes(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    /// base64url of the 65-byte X9.63 point.
    fn public_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public_bytes())
    }

    /// The first 16 characters of base64url(SHA-256(key)).
    fn key_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.public_bytes()))[..16].to_string()
    }

    /// What a human compares: the first 16 hex digits (64 bits) of
    /// SHA-256(key), upper case, in four groups of four.
    fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.public_bytes());
        let hex: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
        format!(
            "{} {} {} {}",
            &hex[..4],
            &hex[4..8],
            &hex[8..12],
            &hex[12..]
        )
    }

    /// base64url of the DER ECDSA P-256/SHA-256 signature of `msg`.
    fn sign(&self, msg: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, msg).unwrap().as_ref())
    }

    /// A valid proof of this key for `grant`, as `device_id` would send it.
    fn proof_for(&self, device_id: &str, grant_id: &str, challenge: &str) -> String {
        self.sign(&grant_bytes(device_id, grant_id, challenge, &self.key_id()))
    }
}

fn grant_bytes(device_id: &str, grant_id: &str, challenge: &str, key_id: &str) -> Vec<u8> {
    format!("nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{key_id}").into_bytes()
}

fn roster_entry(device_id: &str, name: &str, key: &DeviceKey) -> ActRosterEntry {
    ActRosterEntry {
        device_id: device_id.to_string(),
        name: name.to_string(),
        kind: DeviceKind::Iphone,
        public_key: key.public_b64(),
        key_id: key.key_id(),
    }
}

// ── a phone on the primary ────────────────────────────────────────────────────

/// What a `DeviceActState` said.
#[derive(Debug, Clone)]
struct State {
    tier: ActTier,
    key_id: Option<String>,
    hosts: Vec<String>,
    alert: Option<ActAlert>,
}

fn as_state(m: &ServerMsg) -> Option<State> {
    match m {
        ServerMsg::DeviceActState {
            tier,
            key_id,
            hosts_accepted,
            alert,
            ..
        } => Some(State {
            tier: *tier,
            key_id: key_id.clone(),
            hosts: hosts_accepted.clone(),
            alert: *alert,
        }),
        _ => None,
    }
}

/// An open raise, as the device was offered it.
struct Offer {
    grant_id: String,
    challenge: String,
    expires_at: chrono::DateTime<chrono::Utc>,
}

struct Phone {
    id: String,
    token: String,
    conn: Conn,
}

impl Phone {
    /// Mint `name`, connect it, and read its first state (on Watch).
    async fn new(primary: &Rig, name: &str) -> Phone {
        let minted = primary.mint_device(name);
        let mut conn = primary.device(&minted.token, &[], vec![]).await;
        let first = conn
            .next_matching("the first Act state", |m| as_state(m).is_some())
            .await;
        assert_eq!(as_state(&first).unwrap().tier, ActTier::Watch);
        Phone {
            id: minted.device_id,
            token: minted.token,
            conn,
        }
    }

    /// The next `DeviceActState` `pred` accepts (older ones stay unread).
    async fn state(&mut self, what: &str, pred: impl Fn(&State) -> bool) -> State {
        let m = self
            .conn
            .next_matching(what, |m| as_state(m).is_some_and(|s| pred(&s)))
            .await;
        as_state(&m).unwrap()
    }

    /// Forget every frame read so far.
    fn forget(&mut self) {
        self.conn.take_all();
    }

    async fn send_confirm(&mut self, grant_id: &str, public_key: &str, signature: &str) {
        self.conn
            .send(&ClientMsg::DeviceActConfirm {
                grant_id: grant_id.to_string(),
                public_key: public_key.to_string(),
                signature: signature.to_string(),
            })
            .await;
    }

    /// A valid confirm of `offer` with `key`.
    async fn confirm(&mut self, key: &DeviceKey, offer: &Offer) {
        let sig = key.proof_for(&self.id, &offer.grant_id, &offer.challenge);
        self.send_confirm(&offer.grant_id, &key.public_b64(), &sig)
            .await;
    }
}

/// Raise Act on `phone` from `admin`; the offer the phone is sent.
async fn raise_for(admin: &mut Conn, phone: &mut Phone) -> Offer {
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: request_id(),
            device: phone.id.clone(),
            tier: ActTierChange::Act,
        })
        .await;
    match phone
        .conn
        .next_matching("the Act offer", |m| {
            matches!(m, ServerMsg::DeviceActOffer { .. })
        })
        .await
    {
        ServerMsg::DeviceActOffer {
            grant_id,
            challenge,
            expires_at,
        } => Offer {
            grant_id,
            challenge,
            expires_at,
        },
        _ => unreachable!(),
    }
}

/// Raise, confirm with `key`, and wait for the phone to hear it is on Act.
async fn grant_act(admin: &mut Conn, phone: &mut Phone, key: &DeviceKey) -> Offer {
    let offer = raise_for(admin, phone).await;
    phone.confirm(key, &offer).await;
    let state = phone.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(state.key_id.as_deref(), Some(key.key_id().as_str()));
    offer
}

async fn withdraw(admin: &mut Conn, device: &str) {
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: request_id(),
            device: device.to_string(),
            tier: ActTierChange::Watch,
        })
        .await;
}

/// The tier and key fingerprint the primary lists for `id`, and whether it is revoked.
async fn listed(admin: &mut Conn, id: &str) -> (Option<ActTier>, Option<String>, bool) {
    // Everything broadcast so far is older than the answer to this.
    admin.sync().await;
    let (devices, _) = admin.device_list().await;
    let d = devices
        .iter()
        .find(|d| d.id == id)
        .unwrap_or_else(|| panic!("{id} is not listed: {devices:#?}"));
    (
        d.tier,
        d.act_key_fingerprint.clone(),
        d.revoked_at.is_some(),
    )
}

fn registry_json(primary: &Rig) -> Value {
    serde_json::from_slice(&std::fs::read(&primary.registry_path).unwrap()).unwrap()
}

fn record_holds_act(primary: &Rig, id: &str) -> bool {
    registry_json(primary)["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == id && d.get("act").is_some())
}

fn refusal(m: &ServerMsg) -> Option<&str> {
    match m {
        ServerMsg::DeviceAdminError { reason, .. } => Some(reason.as_str()),
        _ => None,
    }
}

fn reply_to(m: &ServerMsg, rid: &str) -> bool {
    matches!(
        m,
        ServerMsg::DeviceActAcceptances { request_id: Some(r), .. }
            | ServerMsg::DeviceAdminError { request_id: r, .. } if r == rid
    )
}

// ── a satellite's operator app ────────────────────────────────────────────────

/// What a satellite's operator app is shown: `(device_id, fingerprint)` pairs.
#[derive(Debug, Clone)]
struct View {
    pending: Vec<(String, String)>,
    accepted: Vec<(String, String)>,
    /// The same entries as the operator app receives them, key ids and all.
    pending_entries: Vec<ActRosterEntryView>,
    accepted_entries: Vec<AcceptedDeviceView>,
}

impl View {
    fn lists_pending(&self, id: &str) -> bool {
        self.pending.iter().any(|(d, _)| d == id)
    }

    fn lists_accepted(&self, id: &str) -> bool {
        self.accepted.iter().any(|(d, _)| d == id)
    }

    /// What the operator app was shown for `id` while it waited for acceptance.
    fn pending_entry(&self, id: &str) -> ActRosterEntryView {
        self.pending_entries
            .iter()
            .find(|e| e.device_id == id)
            .unwrap_or_else(|| panic!("{id} is not pending in {self:#?}"))
            .clone()
    }
}

fn as_view(m: &ServerMsg) -> Option<View> {
    match m {
        ServerMsg::DeviceActAcceptances {
            pending, accepted, ..
        } => Some(View {
            pending: pending
                .iter()
                .map(|e| (e.device_id.clone(), e.fingerprint.clone()))
                .collect(),
            accepted: accepted
                .iter()
                .map(|e| (e.device_id.clone(), e.fingerprint.clone()))
                .collect(),
            pending_entries: pending.clone(),
            accepted_entries: accepted.clone(),
        }),
        _ => None,
    }
}

/// A connection to a satellite's socket that claims to be the Mac app (the
/// rig's fake verifier agrees), with the nonce its `Welcome` carried.
struct App {
    stream: UnixStream,
    nonce: String,
    inbox: Vec<ServerMsg>,
    raw: Vec<String>,
}

impl App {
    async fn connect(socket: &Path) -> App {
        let stream = UnixStream::connect(socket).await.expect("unix connect");
        let mut app = App {
            stream,
            nonce: String::new(),
            inbox: vec![],
            raw: vec![],
        };
        app.send(&Conn::hello(&[], true)).await;
        let welcome = app
            .next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await;
        app.nonce = match welcome {
            ServerMsg::Welcome {
                operator_nonce: Some(nonce),
                ..
            } => nonce,
            other => panic!("not verified as the operator app: {other:?}"),
        };
        app.send(&Conn::subscribe(vec![Topic::Devices])).await;
        app.send(&ClientMsg::Ping).await;
        app.next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
            .await;
        app
    }

    async fn send(&mut self, msg: &ClientMsg) {
        write_frame(
            &mut self.stream,
            serde_json::to_string(msg).unwrap().as_bytes(),
        )
        .await
        .expect("write frame");
    }

    async fn next_matching(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        loop {
            if let Some(i) = self.inbox.iter().position(&pred) {
                return self.inbox.remove(i);
            }
            let bytes = tokio::time::timeout(READ_TIMEOUT, read_frame(&mut self.stream))
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for {what}; unread: {:#?}", self.inbox)
                })
                .unwrap_or_else(|e| panic!("the socket closed waiting for {what}: {e}"));
            let text = String::from_utf8(bytes).expect("utf8 frame");
            let msg: ServerMsg = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("an undecodable frame ({e}): {text}"));
            self.raw.push(text);
            self.inbox.push(msg);
        }
    }

    /// `DeviceActAccept` with the connection's own nonce.
    async fn accept(&mut self, device_id: &str, key_id: &str, accept: bool) -> ServerMsg {
        let nonce = Some(self.nonce.clone());
        self.accept_with(device_id, key_id, accept, nonce).await
    }

    /// `DeviceActAccept` with whatever nonce (or none): the reply to it.
    async fn accept_with(
        &mut self,
        device_id: &str,
        key_id: &str,
        accept: bool,
        operator_nonce: Option<String>,
    ) -> ServerMsg {
        let rid = request_id();
        self.send(&ClientMsg::DeviceActAccept {
            request_id: rid.clone(),
            device_id: device_id.to_string(),
            key_id: key_id.to_string(),
            accept,
            operator_nonce,
        })
        .await;
        self.next_matching("the reply to DeviceActAccept", move |m| reply_to(m, &rid))
            .await
    }

    /// Ask for the view, and keep following it until one satisfies `pred`.
    /// Whatever arrived before the answer is older than it and is ignored.
    async fn wait_view(&mut self, what: &str, pred: impl Fn(&View) -> bool) -> View {
        let rid = request_id();
        self.send(&ClientMsg::DeviceActAcceptancesGet {
            request_id: rid.clone(),
            operator_nonce: Some(self.nonce.clone()),
        })
        .await;
        let mut view = {
            let first = self
                .next_matching("the answer to DeviceActAcceptancesGet", |m| {
                    reply_to(m, &rid)
                })
                .await;
            as_view(&first).unwrap_or_else(|| panic!("the view was refused: {first:?}"))
        };
        self.inbox.retain(|m| as_view(m).is_none());
        while !pred(&view) {
            let next = self.next_matching(what, |m| as_view(m).is_some()).await;
            view = as_view(&next).unwrap();
        }
        view
    }

    /// Wait until the roster lists `phone` pending acceptance.
    async fn wait_pending(&mut self, phone: &Phone) -> View {
        self.wait_view("the device pending acceptance", |v| {
            v.lists_pending(&phone.id)
        })
        .await
    }
}

/// The operator nonce a rig connection's `Welcome` carried.
fn nonce_of(conn: &Conn) -> String {
    match &conn.welcome {
        Some(ServerMsg::Welcome {
            operator_nonce: Some(n),
            ..
        }) => n.clone(),
        other => panic!("not the operator app: {other:?}"),
    }
}

/// A frame the satellite's operator app sent as `conn` (a plain local client).
async fn accept_as(
    conn: &mut Conn,
    device_id: &str,
    key_id: &str,
    operator_nonce: Option<String>,
) -> ServerMsg {
    let rid = request_id();
    conn.send(&ClientMsg::DeviceActAccept {
        request_id: rid.clone(),
        device_id: device_id.to_string(),
        key_id: key_id.to_string(),
        accept: true,
        operator_nonce,
    })
    .await;
    conn.next_matching("the reply to DeviceActAccept", move |m| reply_to(m, &rid))
        .await
}

// ── a hand-written satellite socket on the primary ────────────────────────────

/// A WebSocket the primary admits as a satellite, driven by the test: it can
/// send any uplink frame and keeps every frame the primary writes to it.
struct RawSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    inbox: Vec<Value>,
    seen: Vec<Value>,
}

impl RawSat {
    async fn connect(primary: &Rig, token: &str, host: &str, egress: Egress) -> RawSat {
        let mut req = format!("ws://127.0.0.1:{}", primary.ws_port)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the upgrade");
        let mut sat = RawSat {
            ws,
            inbox: vec![],
            seen: vec![],
        };
        sat.send(&UplinkFrame::Client {
            msg: ClientMsg::Hello {
                capabilities: vec![],
                client_id: format!("raw-{host}"),
                protocol_version: PROTOCOL_VERSION,
                client_kind: None,
                client_build: None,
                role: Some(HelloRole::Satellite {
                    host: host.to_string(),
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
        let host = host.to_string();
        Rig::wait_until("the raw satellite to be admitted", || {
            primary.hub.router().is_connected(&host)
        })
        .await;
        sat
    }

    async fn send(&mut self, frame: &UplinkFrame) {
        self.ws
            .send(Message::Text(serde_json::to_string(frame).unwrap()))
            .await
            .expect("send an uplink frame");
    }

    /// Read one more frame, if one arrives within `within`.
    async fn pull(&mut self, within: Duration) -> bool {
        match tokio::time::timeout(within, self.ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: Value = serde_json::from_str(&t).expect("a JSON frame");
                self.seen.push(v.clone());
                self.inbox.push(v);
                true
            }
            Ok(Some(Ok(_))) => true,
            Ok(_) => panic!("the primary closed the raw satellite's socket"),
            Err(_) => false,
        }
    }

    async fn next(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            if let Some(i) = self.inbox.iter().position(&pred) {
                return self.inbox.remove(i);
            }
            assert!(
                start.elapsed() < READ_TIMEOUT,
                "timed out waiting for {what}; unread: {:#?}",
                self.inbox
            );
            self.pull(Duration::from_millis(100)).await;
        }
    }

    /// A verb the primary answers under its own request id, then a short
    /// quiet read: afterwards `seen` holds whatever the primary had queued for
    /// this socket before the answer.
    async fn settle(&mut self) {
        let rid = request_id();
        self.send(&UplinkFrame::Client {
            msg: ClientMsg::DeviceRevoke {
                request_id: rid.clone(),
                device: "nobody-by-that-name".into(),
            },
        })
        .await;
        self.next("the answer to a probe", |f| {
            f["msg"]["type"] == "device_admin_error" && f["msg"]["request_id"] == rid.as_str()
        })
        .await;
        while self.pull(Duration::from_millis(150)).await {}
    }

    fn roster_frames(&self) -> Vec<&Value> {
        self.seen
            .iter()
            .filter(|f| f["msg"]["type"] == "device_act_roster")
            .collect()
    }
}

async fn raw_sat(primary: &Rig, name: &str, egress: Egress, admin: SatelliteAdmin) -> RawSat {
    let r = primary
        .registry
        .redeem_with_egress(name, DeviceKind::Satellite, Some(admin), Some(egress), None)
        .expect("a satellite record");
    RawSat::connect(primary, &r.token, name, egress).await
}

// ── a crafted primary (modelled on uplink_roundtrip.rs) ───────────────────────

/// A bare WebSocket server standing in for a primary: it records what the
/// satellite sends and can send anything down.
struct FakePrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    to_sat: tokio::sync::mpsc::UnboundedSender<String>,
}

/// Queued in place of a frame: close the satellite's connection (it reconnects).
const DROP_THE_CONNECTION: &str = "\u{0}drop";

async fn fake_primary() -> FakePrimary {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let (to_sat, mut down) = tokio::sync::mpsc::unbounded_channel::<String>();
    let f2 = Arc::clone(&frames);
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let welcome = json!({"uplink": "server", "msg": {
                "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                "daemon_pid": 1, "features": ["uplink"],
            }});
            let mut welcomed = false;
            loop {
                tokio::select! {
                    frame = ws.next() => match frame {
                        Some(Ok(Message::Text(t))) => {
                            let v: Value = serde_json::from_str(&t).unwrap();
                            let is_hello = v["msg"]["type"] == "hello";
                            f2.lock().unwrap().push(v);
                            if is_hello && !welcomed {
                                welcomed = true;
                                ws.send(Message::Text(welcome.to_string())).await.unwrap();
                            }
                        }
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                    Some(down_frame) = down.recv() => {
                        if down_frame == DROP_THE_CONNECTION {
                            break;
                        }
                        ws.send(Message::Text(down_frame)).await.unwrap();
                    }
                }
            }
        }
    });
    FakePrimary {
        port,
        frames,
        to_sat,
    }
}

impl FakePrimary {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    async fn wait_for(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            if let Some(f) = self.frames().into_iter().find(&pred) {
                return f;
            }
            assert!(
                start.elapsed() < READ_TIMEOUT,
                "waiting for {what}; got {:#?}",
                self.frames()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn send(&self, frame: &UplinkFrame) {
        self.to_sat
            .send(serde_json::to_string(frame).unwrap())
            .unwrap();
    }

    /// End the satellite's uplink connection; it dials again. Wait for the
    /// next `hello` (see [`hellos`](Self::hellos)) before sending anything.
    fn drop_connection(&self) {
        self.to_sat.send(DROP_THE_CONNECTION.to_string()).unwrap();
    }

    /// How many times a satellite has said hello (once per connection).
    fn hellos(&self) -> usize {
        self.frames()
            .iter()
            .filter(|f| f["msg"]["type"] == "hello")
            .count()
    }

    /// The accepted lists of every report the satellite has sent, in order.
    fn reports(&self) -> Vec<Vec<(String, String)>> {
        self.frames()
            .iter()
            .filter(|f| f["msg"]["type"] == "device_acceptances_report")
            .map(|f| {
                f["msg"]["accepted"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| {
                        (
                            d["device_id"].as_str().unwrap().to_string(),
                            d["key_id"].as_str().unwrap().to_string(),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    /// A roster from one primary boot whose sequence rises on every call.
    fn send_roster(&self, devices: Vec<ActRosterEntry>) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.send_roster_as(
            "test-boot",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            devices,
        );
    }

    /// A roster with an explicit boot nonce and sequence.
    fn send_roster_as(&self, boot: &str, seq: u64, devices: Vec<ActRosterEntry>) {
        self.send(&UplinkFrame::Server {
            msg: ServerMsg::DeviceActRoster {
                boot: boot.to_string(),
                seq,
                devices,
            },
        });
    }

    /// The satellite's report that lists `device_id` under `key_id`.
    async fn wait_for_report_of(&self, device_id: &str, key_id: &str) {
        let (device_id, key_id) = (device_id.to_string(), key_id.to_string());
        self.wait_for("a report listing the device", move |f| {
            f["msg"]["type"] == "device_acceptances_report"
                && f["msg"]["accepted"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|d| d["device_id"] == device_id && d["key_id"] == key_id)
                })
        })
        .await;
    }
}

/// A primary, an admin client that follows the device list, and a personal
/// satellite with its operator app.
async fn primary_with_personal_sat() -> (Rig, Conn, Sat, App) {
    let primary = Rig::new().await;
    let admin = primary.unix(vec![Topic::Devices], false).await;
    let sat = join(
        &primary,
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
        SatelliteAdmin::Full,
    )
    .await;
    let app = App::connect(&sat.socket).await;
    (primary, admin, sat, app)
}

/// Grant Act to `phone` with `key` and have the satellite's human accept it.
async fn grant_and_accept(
    admin: &mut Conn,
    phone: &mut Phone,
    key: &DeviceKey,
    sat: &Sat,
    app: &mut App,
) {
    grant_act(admin, phone, key).await;
    app.wait_pending(phone).await;
    let reply = app.accept(&phone.id, &key.key_id(), true).await;
    assert!(
        as_view(&reply).is_some_and(|v| v.lists_accepted(&phone.id)),
        "{reply:?}"
    );
    assert!(sat.server.device_accepted(&phone.id).is_some());
    phone
        .state("the host accepting", |s| s.hosts == ["sat"])
        .await;
}

// ── the grant ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn three_steps_grant_act_end_to_end() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();

    // Step 1: a raise from a local client offers the grant and changes nothing.
    let offer = raise_for(&mut admin, &mut phone).await;
    let left = offer.expires_at - chrono::Utc::now();
    assert!(
        left > chrono::Duration::minutes(9) && left <= chrono::Duration::minutes(10),
        "a raise waits ten minutes for the device, not {left}"
    );
    let pending = phone.state("pending", |s| s.tier == ActTier::Pending).await;
    assert_eq!(pending.key_id, None);
    admin
        .next_matching("the list with the device pending", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.id == phone.id && d.tier == Some(ActTier::Pending)))
        })
        .await;
    assert!(sat.server.device_accepted(&phone.id).is_none());

    // Step 2: the device signs the grant with its own key.
    phone.confirm(&key, &offer).await;
    let acted = phone.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(acted.key_id, Some(key.key_id()));
    assert!(acted.hosts.is_empty(), "no satellite has accepted yet");
    assert_eq!(acted.alert, None);
    admin
        .next_matching("the list with the device on Act and its fingerprint", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.id == phone.id
                    && d.tier == Some(ActTier::Act)
                    && d.act_key_fingerprint.as_deref() == Some(key.fingerprint().as_str())))
        })
        .await;

    // The personal satellite is told; nothing is accepted until its human says so.
    let view = app.wait_pending(&phone).await;
    assert_eq!(
        view.pending
            .iter()
            .find(|(id, _)| *id == phone.id)
            .map(|(_, fp)| fp.as_str()),
        Some(key.fingerprint().as_str())
    );
    assert!(view.accepted.is_empty());
    assert!(sat.server.device_accepted(&phone.id).is_none());

    // Step 3: the operator app on the satellite accepts, pinning the key.
    let reply = app.accept(&phone.id, &key.key_id(), true).await;
    let view = as_view(&reply).expect("the new view");
    assert!(view.lists_accepted(&phone.id) && !view.lists_pending(&phone.id));
    assert_eq!(
        sat.server.device_accepted(&phone.id),
        Some(AcceptedDevice {
            device_id: phone.id.clone(),
            key_id: key.key_id(),
        })
    );
    let state = phone
        .state("the host accepting", |s| s.hosts == ["sat"])
        .await;
    assert_eq!(state.tier, ActTier::Act);
    assert_eq!(state.key_id, Some(key.key_id()));
}

#[tokio::test]
async fn a_raise_alone_leaves_the_device_on_watch_and_lapses_after_ten_minutes() {
    let (primary, _admin, sat, mut app) = primary_with_personal_sat().await;
    primary
        .registry
        .set_act_raise_ttl(Duration::from_millis(300));
    let mut phone = Phone::new(&primary, "Phone").await;
    // An agent session is a plain local client; a raise alone is all it can do.
    let mut agent = primary.unix(vec![], false).await;
    let key = DeviceKey::new();

    let offer = raise_for(&mut agent, &mut phone).await;
    let pending = phone.state("pending", |s| s.tier == ActTier::Pending).await;
    assert_eq!((pending.key_id, pending.alert), (None, None));
    assert!(!record_holds_act(&primary, &phone.id));

    // Nobody confirms: the device is told the raise lapsed, and is on Watch.
    let lapsed = phone
        .state("the lapse", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!((lapsed.tier, lapsed.key_id), (ActTier::Watch, None));

    // A late confirm, though validly signed, answers lapsed.
    phone.confirm(&key, &offer).await;
    let late = phone
        .state("the lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!((late.tier, late.key_id), (ActTier::Watch, None));

    let (tier, fingerprint, _) = listed(&mut agent, &phone.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Watch), None));
    assert!(
        !record_holds_act(&primary, &phone.id),
        "an Act that was never granted must never be written"
    );
    // Nothing about the device ever reached the satellite.
    let view = app.wait_view("an empty view", |_| true).await;
    assert!(
        view.pending.is_empty() && view.accepted.is_empty(),
        "{view:?}"
    );
    assert!(sat.server.device_accepted(&phone.id).is_none());
}

#[tokio::test]
async fn a_confirm_after_the_deadline_is_refused_even_before_the_lapse_timer_runs() {
    let primary = Rig::new().await;
    primary
        .registry
        .set_act_raise_ttl(Duration::from_millis(150));
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();

    // Raised straight in the registry, so no lapse timer exists: only the
    // deadline itself can refuse the confirm.
    let (id, raise) = primary
        .registry
        .raise_act(&phone.id, Instant::now())
        .expect("a raise");
    assert_eq!(id, phone.id);
    Rig::wait_until("the deadline to pass", || {
        chrono::Utc::now() > raise.expires_at
    })
    .await;

    phone
        .send_confirm(
            &raise.grant_id,
            &key.public_b64(),
            &key.proof_for(&phone.id, &raise.grant_id, &raise.challenge),
        )
        .await;
    let answer = phone
        .state("the lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!((answer.tier, answer.key_id), (ActTier::Watch, None));
    let (tier, fingerprint, _) = listed(&mut admin, &phone.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Watch), None));
    assert!(!record_holds_act(&primary, &phone.id));
}

#[tokio::test]
async fn a_confirm_without_satellite_acceptance_accepts_nowhere() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let work = join(
        &primary,
        "kobe",
        Egress::Work,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::Full,
    )
    .await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();

    grant_act(&mut admin, &mut phone, &key).await;
    app.wait_pending(&phone).await;
    phone.conn.sync().await;
    assert!(sat.server.device_accepted(&phone.id).is_none());
    assert!(work.server.device_accepted(&phone.id).is_none());
    let states: Vec<State> = phone.conn.take_all().iter().filter_map(as_state).collect();
    assert!(
        states.iter().all(|s| s.hosts.is_empty()),
        "the device was told a host accepts it: {states:#?}"
    );
}

#[tokio::test]
async fn a_second_key_voids_the_raise() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let (first, second) = (DeviceKey::new(), DeviceKey::new());

    let offer = grant_act(&mut admin, &mut phone, &first).await;
    app.wait_pending(&phone).await;
    app.accept(&phone.id, &first.key_id(), true).await;
    assert!(sat.server.device_accepted(&phone.id).is_some());
    phone.state("the host", |s| s.hosts == ["sat"]).await;
    phone.forget();

    // Another holder of the grant answers with a key of its own.
    phone.confirm(&second, &offer).await;
    let voided = phone
        .state("the contest", |s| s.alert == Some(ActAlert::Contested))
        .await;
    assert_eq!(
        (voided.tier, voided.key_id, voided.hosts),
        (ActTier::Watch, None, vec![])
    );
    let broadcast = admin
        .next_matching("the contested notice", |m| {
            matches!(m, ServerMsg::DeviceAdminError { request_id, .. } if request_id.is_empty())
        })
        .await;
    assert_eq!(refusal(&broadcast), Some("act_contested"));

    // The satellite's roster no longer lists the device, so nothing is accepted.
    let view = app
        .wait_view("the device gone", |v| {
            !v.lists_pending(&phone.id) && !v.lists_accepted(&phone.id)
        })
        .await;
    assert!(view.pending.is_empty());
    Rig::wait_until("the satellite to stop accepting", || {
        sat.server.device_accepted(&phone.id).is_none()
    })
    .await;
    let (tier, fingerprint, _) = listed(&mut admin, &phone.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Watch), None));
    assert!(!record_holds_act(&primary, &phone.id));

    // The raise is void: neither key can finish it now.
    phone.confirm(&first, &offer).await;
    let late = phone
        .state("the lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!(late.tier, ActTier::Watch);
}

#[tokio::test]
async fn a_bad_proof_is_refused_and_three_void_the_raise() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let key = DeviceKey::new();
    let other = DeviceKey::new();

    // Two bad proofs leave the raise open: a good one still grants Act.
    let mut patient = Phone::new(&primary, "Patient").await;
    let offer = raise_for(&mut admin, &mut patient).await;
    patient
        .state("pending", |s| s.tier == ActTier::Pending)
        .await;
    let proof_of_other = other.proof_for(&patient.id, &offer.grant_id, &offer.challenge);
    let bad: [(String, String); 2] = [
        // Signed by a key that is not the one presented.
        (key.public_b64(), proof_of_other.clone()),
        // Not a signature at all.
        (key.public_b64(), "AAAA".to_string()),
    ];
    for (public_key, signature) in &bad {
        patient
            .send_confirm(&offer.grant_id, public_key, signature)
            .await;
        patient
            .conn
            .next_matching(
                "a refusal",
                |m| matches!(m, ServerMsg::Error { message } if message == "act_bad_proof"),
            )
            .await;
        let state = patient.state("its state", |_| true).await;
        assert_eq!(state.tier, ActTier::Pending, "{state:?}");
        assert_eq!(state.key_id, None);
    }
    patient.confirm(&key, &offer).await;
    let state = patient.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(state.key_id, Some(key.key_id()));

    // Three bad proofs void the raise: a good one afterwards answers lapsed.
    let mut hasty = Phone::new(&primary, "Hasty").await;
    let offer = raise_for(&mut admin, &mut hasty).await;
    let bad: [(String, String); 3] = [
        (
            key.public_b64(),
            other.proof_for(&hasty.id, &offer.grant_id, &offer.challenge),
        ),
        // A key that is not a P-256 point.
        ("not-a-key".to_string(), "AAAA".to_string()),
        // A signature over another grant's challenge.
        (
            key.public_b64(),
            key.proof_for(&hasty.id, &offer.grant_id, "some-other-challenge"),
        ),
    ];
    for (public_key, signature) in &bad {
        hasty
            .send_confirm(&offer.grant_id, public_key, signature)
            .await;
        hasty
            .conn
            .next_matching(
                "a refusal",
                |m| matches!(m, ServerMsg::Error { message } if message == "act_bad_proof"),
            )
            .await;
    }
    hasty.confirm(&key, &offer).await;
    let late = hasty
        .state("the lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!((late.tier, late.key_id), (ActTier::Watch, None));
    let (tier, fingerprint, _) = listed(&mut admin, &hasty.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Watch), None));
    assert!(!record_holds_act(&primary, &hasty.id));
}

#[tokio::test]
async fn a_confirm_names_only_its_own_device() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut a = Phone::new(&primary, "Alpha").await;
    let mut b = Phone::new(&primary, "Bravo").await;
    let (key_a, key_b) = (DeviceKey::new(), DeviceKey::new());
    let offer_a = raise_for(&mut admin, &mut a).await;
    let offer_b = raise_for(&mut admin, &mut b).await;

    // Bravo answers Alpha's grant: once signing for Alpha's id, once for its own.
    for signed_for in [a.id.clone(), b.id.clone()] {
        let sig = key_b.sign(&grant_bytes(
            &signed_for,
            &offer_a.grant_id,
            &offer_a.challenge,
            &key_b.key_id(),
        ));
        b.send_confirm(&offer_a.grant_id, &key_b.public_b64(), &sig)
            .await;
        let answer = b
            .state("a lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
            .await;
        assert_ne!(answer.tier, ActTier::Act);
    }
    for id in [&a.id, &b.id] {
        let (tier, fingerprint, _) = listed(&mut admin, id).await;
        assert_eq!((tier, fingerprint), (Some(ActTier::Pending), None));
    }

    // Each device can still finish its own raise, and only it.
    a.confirm(&key_a, &offer_a).await;
    a.state("Alpha on Act", |s| s.tier == ActTier::Act).await;
    b.confirm(&key_b, &offer_b).await;
    let b_state = b.state("Bravo on Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(b_state.key_id, Some(key_b.key_id()));
    assert_eq!(
        listed(&mut admin, &a.id).await,
        (Some(ActTier::Act), Some(key_a.fingerprint()), false)
    );
    assert_eq!(
        listed(&mut admin, &b.id).await,
        (Some(ActTier::Act), Some(key_b.fingerprint()), false)
    );
}

#[tokio::test]
async fn a_tcp_peer_and_a_watch_device_cannot_confirm_for_another() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut raised = Phone::new(&primary, "Raised").await;
    let mut watcher = Phone::new(&primary, "Watcher").await;
    let key = DeviceKey::new();
    let offer = raise_for(&mut admin, &mut raised).await;
    let valid = key.proof_for(&raised.id, &offer.grant_id, &offer.challenge);
    let confirm = ClientMsg::DeviceActConfirm {
        grant_id: offer.grant_id.clone(),
        public_key: key.public_b64(),
        signature: valid.clone(),
    };

    // Over the legacy TCP listener, with a proof that is perfectly valid.
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    tcp.send(&confirm).await;
    tcp.sync().await;
    // From a local process, even the Mac app.
    let mut app = primary.unix(vec![], true).await;
    app.send(&confirm).await;
    app.sync().await;
    // From another paired device, which is on Watch with no raise of its own.
    watcher.conn.send(&confirm).await;
    let answer = watcher
        .state("a lapsed answer", |s| s.alert == Some(ActAlert::Lapsed))
        .await;
    assert_eq!(answer.tier, ActTier::Watch);

    assert_eq!(
        listed(&mut admin, &raised.id).await,
        (Some(ActTier::Pending), None, false),
        "nobody but the raised device itself may confirm"
    );
    assert_eq!(
        listed(&mut admin, &watcher.id).await,
        (Some(ActTier::Watch), None, false)
    );
    raised.forget();

    // The raised device's own confirm still works.
    raised
        .send_confirm(&offer.grant_id, &key.public_b64(), &valid)
        .await;
    let state = raised.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(state.key_id, Some(key.key_id()));
}

// ── acceptance on a satellite ─────────────────────────────────────────────────

#[tokio::test]
async fn acceptance_is_operator_app_only() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    app.wait_pending(&phone).await;
    let kid = key.key_id();

    // A plain local client (an agent session), even holding the app's nonce.
    let mut local = Rig::unix_at(&sat.socket, vec![]).await;
    let stolen = Some(app.nonce.clone());
    let answer = accept_as(&mut local, &phone.id, &kid, stolen).await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");
    let rid = request_id();
    local
        .send(&ClientMsg::DeviceActAcceptancesGet {
            request_id: rid.clone(),
            operator_nonce: Some(app.nonce.clone()),
        })
        .await;
    let answer = local
        .next_matching("the answer to the view request", move |m| reply_to(m, &rid))
        .await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");

    // The app's connection without its nonce, and with a wrong one.
    let answer = app.accept_with(&phone.id, &kid, true, None).await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");
    let mut wrong = app.nonce.clone();
    wrong.replace_range(..1, if wrong.starts_with('0') { "1" } else { "0" });
    let answer = app.accept_with(&phone.id, &kid, true, Some(wrong)).await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");
    let rid = request_id();
    app.send(&ClientMsg::DeviceActAcceptancesGet {
        request_id: rid.clone(),
        operator_nonce: None,
    })
    .await;
    let answer = app
        .next_matching("the answer to the view request", move |m| reply_to(m, &rid))
        .await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");

    // None of that stored anything.
    assert!(sat.server.device_accepted(&phone.id).is_none());
    let stored = std::fs::read_to_string(acceptance_file(&sat)).unwrap_or_default();
    assert!(
        !stored.contains(&phone.id),
        "a refused acceptance was written down"
    );

    // On a primary there is nothing to accept for: the operator app is told so.
    let mut on_primary = primary.unix(vec![], true).await;
    let nonce = Some(nonce_of(&on_primary));
    let answer = accept_as(&mut on_primary, &phone.id, &kid, nonce).await;
    assert_eq!(refusal(&answer), Some("not_a_satellite"), "{answer:?}");
    let mut plain_on_primary = primary.unix(vec![], false).await;
    let answer = accept_as(&mut plain_on_primary, &phone.id, &kid, Some("x".into())).await;
    assert_eq!(refusal(&answer), Some("not_permitted"), "{answer:?}");

    // The verified app with its nonce is the one that can.
    let reply = app.accept(&phone.id, &kid, true).await;
    assert!(as_view(&reply).is_some_and(|v| v.lists_accepted(&phone.id)));
    assert!(sat.server.device_accepted(&phone.id).is_some());
}

#[tokio::test]
async fn a_primary_cannot_accept_a_device_for_its_satellites_human() {
    // A crafted primary relays the verb down the uplink as a routed request:
    // it is dropped, whatever it says, and nothing is stored.
    let fake = fake_primary().await;
    let sat = start(
        fake.url(),
        "tok",
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
    );
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    let mut app = App::connect(&sat.socket).await;
    let key = DeviceKey::new();
    let entry = roster_entry("dev_crafted", "Phone", &key);
    fake.send_roster(vec![entry]);
    app.wait_view("the device pending", |v| v.lists_pending("dev_crafted"))
        .await;

    for (i, accept) in [true, false].into_iter().enumerate() {
        fake.send(&UplinkFrame::Request {
            id: format!("forged{i}"),
            device_id: None,
            replay_end: false,
            msg: ClientMsg::DeviceActAccept {
                request_id: "r".into(),
                device_id: "dev_crafted".into(),
                key_id: key.key_id(),
                accept,
                operator_nonce: Some(app.nonce.clone()),
            },
        });
    }
    // A real read, answered after the forged ones were handled.
    fake.send(&UplinkFrame::Request {
        id: "read1".into(),
        device_id: None,
        replay_end: false,
        msg: ClientMsg::SessionList { host: None },
    });
    fake.wait_for("the answer to the read", |f| {
        f["uplink"] == "reply" && f["id"] == "read1"
    })
    .await;
    assert!(
        fake.frames()
            .iter()
            .filter(|f| f["uplink"] == "reply")
            .all(|f| f["id"] == "read1"),
        "a forged acceptance was answered: {:#?}",
        fake.frames()
    );
    assert!(sat.server.device_accepted("dev_crafted").is_none());

    // The same roster entry is accepted when the operator app asks.
    let reply = app.accept("dev_crafted", &key.key_id(), true).await;
    assert!(as_view(&reply).is_some_and(|v| v.lists_accepted("dev_crafted")));
    assert!(sat.server.device_accepted("dev_crafted").is_some());
    fake.wait_for_report_of("dev_crafted", &key.key_id()).await;
}

#[tokio::test]
async fn acceptance_pins_the_key() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let (old, new) = (DeviceKey::new(), DeviceKey::new());
    grant_and_accept(&mut admin, &mut phone, &old, &sat, &mut app).await;

    // Withdrawn on the primary, then raised again and confirmed with a new key.
    withdraw(&mut admin, &phone.id).await;
    Rig::wait_until("the satellite to stop accepting", || {
        sat.server.device_accepted(&phone.id).is_none()
    })
    .await;
    phone.state("Watch", |s| s.tier == ActTier::Watch).await;
    phone.forget();
    grant_act(&mut admin, &mut phone, &new).await;
    let view = app.wait_pending(&phone).await;
    assert_eq!(
        view.pending
            .iter()
            .find(|(id, _)| *id == phone.id)
            .map(|(_, fp)| fp.as_str()),
        Some(new.fingerprint().as_str()),
        "the human is shown the new key"
    );

    // What was accepted was the old key, so nothing is accepted now.
    assert!(sat.server.device_accepted(&phone.id).is_none());
    phone.conn.sync().await;
    let states: Vec<State> = phone.conn.take_all().iter().filter_map(as_state).collect();
    assert!(
        states.iter().all(|s| s.hosts.is_empty()),
        "the device was told a host accepts its new key: {states:#?}"
    );
    // Accepting what the human was shown before is refused; the new key works.
    let stale = app.accept(&phone.id, &old.key_id(), true).await;
    assert_eq!(refusal(&stale), Some("key_changed"), "{stale:?}");
    assert!(sat.server.device_accepted(&phone.id).is_none());
    app.accept(&phone.id, &new.key_id(), true).await;
    assert_eq!(
        sat.server.device_accepted(&phone.id),
        Some(AcceptedDevice {
            device_id: phone.id.clone(),
            key_id: new.key_id(),
        })
    );
    phone
        .state("the host accepting the new key", |s| s.hosts == ["sat"])
        .await;
}

#[tokio::test]
async fn revoke_or_withdraw_on_the_primary_unaccepts_everywhere_at_once() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut withdrawn = Phone::new(&primary, "Withdrawn").await;
    let mut revoked = Phone::new(&primary, "Revoked").await;
    let (key_w, key_r) = (DeviceKey::new(), DeviceKey::new());
    grant_and_accept(&mut admin, &mut withdrawn, &key_w, &sat, &mut app).await;
    grant_and_accept(&mut admin, &mut revoked, &key_r, &sat, &mut app).await;
    withdrawn.forget();

    // Withdraw: within one roster round trip the satellite stops accepting.
    let started = Instant::now();
    withdraw(&mut admin, &withdrawn.id).await;
    Rig::wait_until(
        "the satellite to stop accepting the withdrawn device",
        || sat.server.device_accepted(&withdrawn.id).is_none(),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let state = withdrawn.state("Watch", |s| s.tier == ActTier::Watch).await;
    assert_eq!((state.key_id, state.hosts), (None, vec![]));
    assert!(!record_holds_act(&primary, &withdrawn.id));
    assert!(
        sat.server.device_accepted(&revoked.id).is_some(),
        "another device is not collateral"
    );

    // Revoke: the device is closed, the satellite stops accepting, the record
    // keeps no Act.
    let answer = admin.revoke(&revoked.id).await;
    assert!(
        matches!(answer, ServerMsg::DeviceRevoked { .. }),
        "{answer:?}"
    );
    revoked
        .conn
        .expect_close_within(Duration::from_secs(2))
        .await;
    Rig::wait_until("the satellite to stop accepting the revoked device", || {
        sat.server.device_accepted(&revoked.id).is_none()
    })
    .await;
    let view = app
        .wait_view("neither device listed", |v| {
            !v.lists_pending(&revoked.id) && !v.lists_accepted(&revoked.id)
        })
        .await;
    assert!(!view.lists_accepted(&withdrawn.id));
    let (tier, fingerprint, is_revoked) = listed(&mut admin, &revoked.id).await;
    assert!(is_revoked);
    assert_ne!(tier, Some(ActTier::Act), "a revoked device is not on Act");
    assert_eq!(fingerprint, None, "a revoked device keeps no key");
    assert!(!record_holds_act(&primary, &revoked.id));
}

#[tokio::test]
async fn withdrawing_on_the_satellite_is_immediate() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_and_accept(&mut admin, &mut phone, &key, &sat, &mut app).await;
    phone.forget();

    let reply = app.accept(&phone.id, &key.key_id(), false).await;
    let view = as_view(&reply).unwrap_or_else(|| panic!("{reply:?}"));
    assert!(!view.lists_accepted(&phone.id), "{view:?}");
    assert!(
        sat.server.device_accepted(&phone.id).is_none(),
        "the withdrawal is effective when the answer arrives"
    );
    // The device hears that the host no longer accepts it, and keeps Act.
    let state = phone
        .state("the host gone", |s| {
            s.tier == ActTier::Act && s.hosts.is_empty()
        })
        .await;
    assert_eq!(state.key_id, Some(key.key_id()));

    // The device is still on the roster: the human can accept it again.
    let again = app.accept(&phone.id, &key.key_id(), true).await;
    assert!(as_view(&again).is_some_and(|v| v.lists_accepted(&phone.id)));
    assert!(sat.server.device_accepted(&phone.id).is_some());
}

// ── what the primary tells whom ───────────────────────────────────────────────

#[tokio::test]
async fn a_work_satellite_is_sent_the_roster_and_its_report_counts_for_decisions_only() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut work = raw_sat(&primary, "kobe", Egress::Work, SatelliteAdmin::RevokeOnly).await;
    let mut personal = raw_sat(
        &primary,
        "sat2",
        Egress::Personal,
        SatelliteAdmin::RevokeOnly,
    )
    .await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    assert_eq!(primary.hub.report_drops(), 0);

    grant_act(&mut admin, &mut phone, &key).await;

    // Both satellites are sent the roster, with the key each will pin (a work
    // satellite takes a device's answer to a decision, and needs it).
    for (name, sat) in [("the personal", &mut personal), ("the work", &mut work)] {
        let roster = sat
            .next(&format!("the roster for {name} satellite"), |f| {
                f["uplink"] == "server"
                    && f["msg"]["type"] == "device_act_roster"
                    && f["msg"]["devices"]
                        .as_array()
                        .is_some_and(|d| d.iter().any(|e| e["device_id"] == phone.id.as_str()))
            })
            .await;
        let entry = &roster["msg"]["devices"][0];
        assert_eq!(entry["public_key"], key.public_b64().as_str(), "{name}");
        assert_eq!(entry["key_id"], key.key_id().as_str(), "{name}");
    }

    // A work satellite's report for the device's current key is applied: the
    // device is accepted there for a decision's answer and for nothing else.
    phone.forget();
    let phone_id = phone.id.clone();
    let report = |key_id: &str| UplinkFrame::Client {
        msg: ClientMsg::DeviceAcceptancesReport {
            accepted: vec![AcceptedDevice {
                device_id: phone_id.clone(),
                key_id: key_id.to_string(),
            }],
        },
    };
    // A report for a key the device no longer holds counts for nothing.
    work.send(&report("AAAAAAAAAAAAAAAA")).await;
    work.settle().await;
    assert!(!primary.hub.host_accepts_decisions("kobe", &phone.id));
    work.send(&report(&key.key_id())).await;
    Rig::wait_until("the work report to be applied", || {
        primary.hub.host_accepts_decisions("kobe", &phone.id)
    })
    .await;
    assert!(
        !primary.hub.host_accepts("kobe", &phone.id),
        "a work host is not an accepting host for sends, approvals or answers"
    );
    assert_eq!(primary.hub.report_drops(), 0, "nothing is dropped now");

    // What the device is told is unchanged: the work host is not listed to it.
    phone.conn.sync().await;
    let states: Vec<State> = phone.conn.take_all().iter().filter_map(as_state).collect();
    assert!(
        states.iter().all(|s| s.hosts.is_empty()),
        "a work satellite's report changed what the device is told: {states:#?}"
    );

    // A personal satellite's report for a key the device no longer holds counts
    // for nothing; for its current key it names the host.
    personal.send(&report("AAAAAAAAAAAAAAAA")).await;
    personal.settle().await;
    phone.conn.sync().await;
    let states: Vec<State> = phone.conn.take_all().iter().filter_map(as_state).collect();
    assert!(states.iter().all(|s| s.hosts.is_empty()), "{states:#?}");
    personal.send(&report(&key.key_id())).await;
    let state = phone
        .state("the personal host accepting", |s| s.hosts == ["sat2"])
        .await;
    assert_eq!(
        (state.tier, state.key_id),
        (ActTier::Act, Some(key.key_id()))
    );
    assert!(primary.hub.host_accepts("sat2", &phone.id));
}

#[tokio::test]
async fn a_satellite_with_no_roster_accepts_nothing() {
    // After the uplink drops.
    {
        let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
        let mut phone = Phone::new(&primary, "Phone").await;
        let key = DeviceKey::new();
        grant_and_accept(&mut admin, &mut phone, &key, &sat, &mut app).await;
        phone.forget();

        // The satellite's own record is revoked: its uplink ends and cannot return.
        primary
            .registry
            .revoke("sat", RevokedBy::Operator)
            .expect("revoke the satellite record");
        Rig::wait_until("the uplink to drop", || {
            !primary.hub.router().is_connected("sat")
        })
        .await;
        Rig::wait_until("the satellite to stop accepting", || {
            sat.server.device_accepted(&phone.id).is_none()
        })
        .await;
        let view = app
            .wait_view("an empty view", |v| v.accepted.is_empty())
            .await;
        assert!(view.pending.is_empty(), "{view:?}");
        phone
            .state("no host", |s| s.tier == ActTier::Act && s.hosts.is_empty())
            .await;
    }

    // Before the first roster: an acceptance that survived a restart counts for
    // nothing until the primary says the device still holds that key.
    let key = DeviceKey::new();
    let entry = roster_entry("dev_persisted", "Phone", &key);
    let first = fake_primary().await;
    let sat1 = start(
        first.url(),
        "tok",
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
    );
    first
        .wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    let mut app1 = App::connect(&sat1.socket).await;
    first.send_roster(vec![entry.clone()]);
    app1.wait_view("pending", |v| v.lists_pending("dev_persisted"))
        .await;
    app1.accept("dev_persisted", &key.key_id(), true).await;
    assert!(sat1.server.device_accepted("dev_persisted").is_some());
    first
        .wait_for_report_of("dev_persisted", &key.key_id())
        .await;

    let saved = acceptance_file(&sat1);
    let second = fake_primary().await;
    let sat2 = start_with_key(
        second.url(),
        "tok",
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
        |tag_key| {
            std::fs::copy(
                &saved,
                tag_key.parent().unwrap().join("device-acceptances.json"),
            )
            .expect("carry the acceptance over");
        },
    );
    second
        .wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    let mut app2 = App::connect(&sat2.socket).await;
    assert!(sat2.server.device_accepted("dev_persisted").is_none());
    let view = app2.wait_view("a view", |_| true).await;
    assert!(
        view.accepted.is_empty() && view.pending.is_empty(),
        "{view:?}"
    );

    // The roster arrives: now the acceptance holds, and the primary is told.
    second.send_roster(vec![entry.clone()]);
    Rig::wait_until("the persisted acceptance to hold", || {
        sat2.server.device_accepted("dev_persisted").is_some()
    })
    .await;
    second
        .wait_for_report_of("dev_persisted", &key.key_id())
        .await;
    // And a roster without the device ends it.
    second.send_roster(vec![]);
    Rig::wait_until("the acceptance to end", || {
        sat2.server.device_accepted("dev_persisted").is_none()
    })
    .await;
}

#[tokio::test]
async fn raise_from_a_satellite_mac_app_needs_full_and_withdraw_needs_revoke_only() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let full = join(
        &primary,
        "full",
        Egress::Personal,
        SatelliteAdmin::Full,
        SatelliteAdmin::Full,
    )
    .await;
    let revoke_only = join(
        &primary,
        "revoker",
        Egress::Personal,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::Full,
    )
    .await;
    let reader = join(
        &primary,
        "reader",
        Egress::Personal,
        SatelliteAdmin::ReadOnly,
        SatelliteAdmin::Full,
    )
    .await;
    let mut at_full = Rig::unix_at(&full.socket, vec![Topic::Devices]).await;
    let mut at_revoker = Rig::unix_at(&revoke_only.socket, vec![Topic::Devices]).await;
    let mut at_reader = Rig::unix_at(&reader.socket, vec![Topic::Devices]).await;
    for (conn, level) in [
        (&mut at_full, SatelliteAdmin::Full),
        (&mut at_revoker, SatelliteAdmin::RevokeOnly),
        (&mut at_reader, SatelliteAdmin::ReadOnly),
    ] {
        conn.next_matching(
            "its level",
            |m| matches!(m, ServerMsg::DeviceAdminLevel { level: l, .. } if *l == level),
        )
        .await;
    }
    let tier_verb = |tier| {
        let rid = request_id();
        (
            rid.clone(),
            ClientMsg::DeviceSetTier {
                request_id: rid,
                device: "Phone".into(),
                tier,
            },
        )
    };
    async fn refused(conn: &mut Conn, rid: &str) -> String {
        let rid = rid.to_string();
        let m = conn
            .next_matching("a refusal", move |m| {
                matches!(m, ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid)
            })
            .await;
        refusal(&m).unwrap().to_string()
    }

    // Raising: only `full`. Neither a revoke-only nor a read-only Mac may.
    for conn in [&mut at_revoker, &mut at_reader] {
        let (rid, verb) = tier_verb(ActTierChange::Act);
        conn.send(&verb).await;
        assert_eq!(refused(conn, &rid).await, "not_permitted_on_this_mac");
    }
    // The primary judges by the satellite's own level too, whatever the satellite
    // itself thought: a hand-written revoke-only uplink is refused as well.
    let mut crafted = raw_sat(
        &primary,
        "crafted",
        Egress::Personal,
        SatelliteAdmin::RevokeOnly,
    )
    .await;
    let (rid, verb) = tier_verb(ActTierChange::Act);
    crafted.send(&UplinkFrame::Client { msg: verb }).await;
    let answer = crafted
        .next("a refusal", |f| {
            f["msg"]["type"] == "device_admin_error" && f["msg"]["request_id"] == rid.as_str()
        })
        .await;
    assert_eq!(answer["msg"]["reason"], "not_permitted_on_this_mac");
    phone.conn.sync().await;
    assert!(
        phone
            .conn
            .take_all()
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceActOffer { .. })),
        "a raise that was refused still reached the device"
    );
    assert_eq!(
        listed(&mut admin, &phone.id).await,
        (Some(ActTier::Watch), None, false)
    );

    // A `full` Mac raises; the device confirms.
    let (_, verb) = tier_verb(ActTierChange::Act);
    at_full.send(&verb).await;
    let offer = match phone
        .conn
        .next_matching("the offer", |m| {
            matches!(m, ServerMsg::DeviceActOffer { .. })
        })
        .await
    {
        ServerMsg::DeviceActOffer {
            grant_id,
            challenge,
            expires_at,
        } => Offer {
            grant_id,
            challenge,
            expires_at,
        },
        _ => unreachable!(),
    };
    phone.confirm(&key, &offer).await;
    phone.state("Act", |s| s.tier == ActTier::Act).await;

    // Withdrawing: `revoke_only` and up. A read-only Mac may not.
    let (rid, verb) = tier_verb(ActTierChange::Watch);
    at_reader.send(&verb).await;
    assert_eq!(
        refused(&mut at_reader, &rid).await,
        "not_permitted_on_this_mac"
    );
    assert_eq!(
        listed(&mut admin, &phone.id).await,
        (Some(ActTier::Act), Some(key.fingerprint()), false)
    );
    let (_, verb) = tier_verb(ActTierChange::Watch);
    at_revoker.send(&verb).await;
    let state = phone.state("Watch", |s| s.tier == ActTier::Watch).await;
    assert_eq!(state.key_id, None);
    assert_eq!(
        listed(&mut admin, &phone.id).await,
        (Some(ActTier::Watch), None, false)
    );
}

#[tokio::test]
async fn the_registry_never_prints_a_key_or_token() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_and_accept(&mut admin, &mut phone, &key, &sat, &mut app).await;
    withdraw(&mut admin, &phone.id).await;
    phone.state("Watch", |s| s.tier == ActTier::Watch).await;
    admin.sync().await;
    app.wait_view("a view", |_| true).await;

    let public_key = key.public_b64();
    let hash = token_hash(&phone.token);
    let secrets = [
        ("the public key", public_key.as_str()),
        ("the token", phone.token.as_str()),
        ("the token hash", hash.as_str()),
    ];

    // The device list: fingerprints only.
    let devices = admin.raw.join("\n");
    assert!(devices.contains(r#""act_key_fingerprint""#), "{devices}");
    assert!(!devices.contains("public_key"), "{devices}");
    // The satellite's view for its human: fingerprints only.
    let views = app.raw.join("\n");
    assert!(views.contains(&key.fingerprint()), "{views}");
    assert!(!views.contains("public_key"), "{views}");
    let logs = captured_logs();
    let device_side = phone.conn.raw.join("\n");
    for (what, secret) in secrets {
        assert!(!devices.contains(secret), "the device list printed {what}");
        assert!(
            !views.contains(secret),
            "the acceptance view printed {what}"
        );
        assert!(!logs.contains(secret), "the logs printed {what}");
        assert!(!device_side.contains(secret), "the device was sent {what}");
    }
    // A token is kept only as a hash on disk.
    let on_disk = std::fs::read_to_string(&primary.registry_path).unwrap();
    assert!(
        !on_disk.contains(&phone.token),
        "devices.json holds a token"
    );
}

// ── the fingerprint, wherever a human reads it ───────────────────────────────

/// 16 upper-case hex digits in four groups of four: `4F2A 91C3 7B10 E5D2`.
fn assert_sixteen_hex_digits(fp: &str, from: &str) {
    let groups: Vec<&str> = fp.split(' ').collect();
    assert_eq!(groups.len(), 4, "{from}: {fp:?}");
    assert!(
        groups.iter().all(|g| g.len() == 4
            && g.chars()
                .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))),
        "{from}: {fp:?} is not 16 upper-case hex digits in four groups"
    );
}

#[tokio::test]
async fn the_fingerprint_is_sixteen_hex_digits_in_four_groups_wherever_it_is_shown() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;

    // The primary's device list.
    let (_, listed_fp, _) = listed(&mut admin, &phone.id).await;
    let listed_fp = listed_fp.expect("a fingerprint on Act");
    assert_sixteen_hex_digits(&listed_fp, "the device list");
    assert_eq!(listed_fp, key.fingerprint());

    // The satellite's view while the human decides, and after.
    let view = app.wait_pending(&phone).await;
    let shown = view.pending_entry(&phone.id).fingerprint;
    assert_sixteen_hex_digits(&shown, "the satellite's pending view");
    assert_eq!(shown, key.fingerprint());
    app.accept(&phone.id, &key.key_id(), true).await;
    let view = app
        .wait_view("accepted", |v| v.lists_accepted(&phone.id))
        .await;
    let kept = &view.accepted_entries[0].fingerprint;
    assert_sixteen_hex_digits(kept, "the satellite's accepted view");
    assert_eq!(*kept, key.fingerprint());
    assert!(sat.server.device_accepted(&phone.id).is_some());

    // `nostromo device list`.
    let client = nostromo::ipc::DaemonClient::connect(&primary.socket_path)
        .await
        .expect("connect to the daemon");
    let mut out = Shared::default();
    nostromo::device_cli::list(&client, false, &mut out)
        .await
        .expect("device list ran");
    assert!(
        out.text().contains(&format!("act {}", key.fingerprint())),
        "{}",
        out.text()
    );
}

// ── a phone that connects after the raise is still offered the grant ─────────

/// The offer among `frames`, if there is one.
fn offer_in(frames: &[ServerMsg]) -> Option<Offer> {
    frames.iter().find_map(|m| match m {
        ServerMsg::DeviceActOffer {
            grant_id,
            challenge,
            expires_at,
        } => Some(Offer {
            grant_id: grant_id.clone(),
            challenge: challenge.clone(),
            expires_at: *expires_at,
        }),
        _ => None,
    })
}

/// Connect a phone that was minted and is not connected yet.
async fn connect(primary: &Rig, minted: &Minted) -> Phone {
    Phone {
        id: minted.device_id.clone(),
        token: minted.token.clone(),
        conn: primary.device(&minted.token, &[], vec![]).await,
    }
}

/// Another connection of the same phone (same credential).
async fn reconnect(primary: &Rig, of: &Phone) -> Phone {
    Phone {
        id: of.id.clone(),
        token: of.token.clone(),
        conn: primary.device(&of.token, &[], vec![]).await,
    }
}

/// Raise `id` (a phone nobody is connected as) and wait for the primary to list it pending.
async fn raise_unconnected(admin: &mut Conn, id: &str) {
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: request_id(),
            device: id.to_string(),
            tier: ActTierChange::Act,
        })
        .await;
    admin
        .next_matching("the list with the device pending", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.id == id && d.tier == Some(ActTier::Pending)))
        })
        .await;
}

/// The frames a freshly connected phone started with: its state, and whether it was offered a grant.
fn first_frames(phone: &mut Phone) -> (State, Option<Offer>) {
    let frames = phone.conn.take_all();
    let state = frames
        .iter()
        .find_map(as_state)
        .unwrap_or_else(|| panic!("no Act state on connect: {frames:#?}"));
    (state, offer_in(&frames))
}

#[tokio::test]
async fn a_phone_that_connects_after_the_raise_is_offered_the_open_grant_and_can_confirm_it() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let minted = primary.mint_device("Phone");
    let key = DeviceKey::new();
    // Raised while nobody is connected as the phone: the offer reaches no one.
    raise_unconnected(&mut admin, &minted.device_id).await;

    let mut phone = connect(&primary, &minted).await;
    let (state, offer) = first_frames(&mut phone);
    assert_eq!(
        (state.tier, state.key_id, state.alert),
        (ActTier::Pending, None, None)
    );
    let offer = offer.expect("the open raise is offered to the phone that connects");
    let left = offer.expires_at - chrono::Utc::now();
    assert!(
        left > chrono::Duration::minutes(9) && left <= chrono::Duration::minutes(10),
        "{left}"
    );

    // The offer it was given is one it can finish.
    phone.confirm(&key, &offer).await;
    let acted = phone.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(acted.key_id, Some(key.key_id()));
    assert_eq!(
        listed(&mut admin, &minted.device_id).await,
        (Some(ActTier::Act), Some(key.fingerprint()), false)
    );
}

#[tokio::test]
async fn the_offer_a_late_connection_gets_is_the_grant_the_raise_made() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut witness = Phone::new(&primary, "Phone").await;
    let live = raise_for(&mut admin, &mut witness).await;

    let mut late = reconnect(&primary, &witness).await;
    let (state, again) = first_frames(&mut late);
    assert_eq!(state.tier, ActTier::Pending);
    let again = again.expect("offered again");
    assert_eq!(
        (&again.grant_id, &again.challenge, again.expires_at),
        (&live.grant_id, &live.challenge, live.expires_at),
        "the same grant, not a new raise"
    );

    // Either connection can answer it, once.
    let key = DeviceKey::new();
    late.confirm(&key, &again).await;
    late.state("Act", |s| s.tier == ActTier::Act).await;
    witness.state("Act", |s| s.tier == ActTier::Act).await;
}

#[tokio::test]
async fn once_the_device_confirmed_a_connecting_phone_is_still_offered_the_grant_until_the_deadline(
) {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let live = grant_act(&mut admin, &mut phone, &key).await;

    let mut again = reconnect(&primary, &phone).await;
    let (state, offer) = first_frames(&mut again);
    assert_eq!(
        (state.tier, state.key_id),
        (ActTier::Act, Some(key.key_id()))
    );
    let offer = offer.expect("the open raise is offered again after the confirm");
    assert_eq!(
        (&offer.grant_id, &offer.challenge),
        (&live.grant_id, &live.challenge),
        "the same grant"
    );
    // The phone that holds Act with its own key confirms again: nothing changes.
    again.confirm(&key, &offer).await;
    let same = again.state("Act again", |s| s.tier == ActTier::Act).await;
    assert_eq!(same.key_id, Some(key.key_id()));
    assert!(record_holds_act(&primary, &phone.id));
}

#[tokio::test]
async fn a_token_holder_who_confirms_first_cannot_keep_the_real_phone_from_voiding_the_grant() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let minted = primary.mint_device("Phone");
    raise_unconnected(&mut admin, &minted.device_id).await;

    // An attacker holding the copied token connects, takes the offer and confirms with its key.
    let mut attacker = connect(&primary, &minted).await;
    let (_, offer) = first_frames(&mut attacker);
    let stolen = offer.expect("the attacker is offered the grant");
    let attacker_key = DeviceKey::new();
    attacker.confirm(&attacker_key, &stolen).await;
    attacker
        .state("the attacker's Act", |s| s.tier == ActTier::Act)
        .await;

    // The real phone connects inside the window: it is still offered the grant,
    // and sees Act under a key that is not its own.
    let mut real = connect(&primary, &minted).await;
    let (state, offer) = first_frames(&mut real);
    assert_eq!(
        (state.tier, state.key_id.clone()),
        (ActTier::Act, Some(attacker_key.key_id()))
    );
    let offer = offer.expect("the real phone is offered the open grant");
    assert_eq!(offer.grant_id, stolen.grant_id);

    // Its confirm with its own key voids the grant; both connections hear why.
    let real_key = DeviceKey::new();
    real.confirm(&real_key, &offer).await;
    for (who, conn) in [("real phone", &mut real), ("attacker", &mut attacker)] {
        let voided = conn
            .state(who, |s| s.alert == Some(ActAlert::Contested))
            .await;
        assert_eq!(
            (voided.tier, voided.key_id),
            (ActTier::Watch, None),
            "{who}"
        );
    }
    let broadcast = admin
        .next_matching("the contested notice", |m| {
            refusal(m) == Some("act_contested")
        })
        .await;
    assert_eq!(refusal(&broadcast), Some("act_contested"));
    assert!(!record_holds_act(&primary, &minted.device_id));
}

#[tokio::test]
async fn once_the_raise_lapsed_a_connecting_phone_is_not_offered_the_grant() {
    let primary = Rig::new().await;
    primary
        .registry
        .set_act_raise_ttl(Duration::from_millis(300));
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let minted = primary.mint_device("Phone");
    raise_unconnected(&mut admin, &minted.device_id).await;
    Rig::wait_until("the raise to lapse", || {
        primary
            .registry
            .act_tier(&minted.device_id, Instant::now())
            .0
            == ActTier::Watch
    })
    .await;

    let mut phone = connect(&primary, &minted).await;
    let (state, offer) = first_frames(&mut phone);
    assert_eq!((state.tier, state.key_id), (ActTier::Watch, None));
    assert!(offer.is_none(), "a lapsed raise was offered");
}

#[tokio::test]
async fn a_raise_past_its_deadline_is_not_offered_even_before_the_lapse_timer_runs() {
    let primary = Rig::new().await;
    primary
        .registry
        .set_act_raise_ttl(Duration::from_millis(150));
    let minted = primary.mint_device("Phone");
    // Raised straight in the registry: no lapse timer exists to clean it up, so
    // only the deadline itself can keep the offer back.
    primary
        .registry
        .raise_act(&minted.device_id, Instant::now())
        .expect("a raise");
    Rig::wait_until("the deadline to pass", || {
        primary
            .registry
            .act_tier(&minted.device_id, Instant::now())
            .0
            == ActTier::Watch
    })
    .await;

    let mut phone = connect(&primary, &minted).await;
    let (state, offer) = first_frames(&mut phone);
    assert_eq!(state.tier, ActTier::Watch);
    assert!(offer.is_none(), "an expired raise was offered");
}

#[tokio::test]
async fn a_withdrawn_raise_is_not_offered_to_a_connecting_phone() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let minted = primary.mint_device("Phone");
    raise_unconnected(&mut admin, &minted.device_id).await;
    withdraw(&mut admin, &minted.device_id).await;
    assert_eq!(
        listed(&mut admin, &minted.device_id).await,
        (Some(ActTier::Watch), None, false)
    );

    let mut phone = connect(&primary, &minted).await;
    let (state, offer) = first_frames(&mut phone);
    assert_eq!(state.tier, ActTier::Watch);
    assert!(offer.is_none(), "a withdrawn raise was offered");
}

#[tokio::test]
async fn a_raise_voided_by_three_bad_proofs_is_not_offered_to_a_connecting_phone() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let offer = raise_for(&mut admin, &mut phone).await;
    for _ in 0..3 {
        phone
            .send_confirm(&offer.grant_id, &key.public_b64(), "AAAA")
            .await;
        phone
            .conn
            .next_matching(
                "a refusal",
                |m| matches!(m, ServerMsg::Error { message } if message == "act_bad_proof"),
            )
            .await;
    }

    let mut again = reconnect(&primary, &phone).await;
    let (state, offer) = first_frames(&mut again);
    assert_eq!((state.tier, state.key_id), (ActTier::Watch, None));
    assert!(offer.is_none(), "a voided raise was offered");
}

#[tokio::test]
async fn a_device_is_never_offered_another_devices_grant() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut bystander = Phone::new(&primary, "Bystander").await;
    let raised = primary.mint_device("Raised");
    raise_unconnected(&mut admin, &raised.device_id).await;

    // Connected before the raise, and connecting after it.
    bystander.conn.sync().await;
    assert!(offer_in(&bystander.conn.take_all()).is_none());
    let other = primary.mint_device("Other");
    let mut other = connect(&primary, &other).await;
    let (state, offer) = first_frames(&mut other);
    assert_eq!(state.tier, ActTier::Watch);
    assert!(offer.is_none(), "another device's grant was offered");

    // The raised device itself is offered it.
    let mut phone = connect(&primary, &raised).await;
    let (state, offer) = first_frames(&mut phone);
    assert_eq!(state.tier, ActTier::Pending);
    assert!(offer.is_some());
}

// ── what the satellite's human is shown is what is accepted ──────────────────

#[tokio::test]
async fn an_accept_built_only_from_the_satellites_pending_entry_is_accepted() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;

    // Everything the accept carries comes from what the view said.
    let shown = app.wait_pending(&phone).await.pending_entry(&phone.id);
    let reply = app.accept(&shown.device_id, &shown.key_id, true).await;
    let view = as_view(&reply).unwrap_or_else(|| panic!("refused: {reply:?}"));
    assert!(view.lists_accepted(&phone.id) && !view.lists_pending(&phone.id));
    // What it pinned is the phone's key, by the contract's own arithmetic.
    assert_eq!(
        sat.server.device_accepted(&phone.id),
        Some(AcceptedDevice {
            device_id: phone.id.clone(),
            key_id: key.key_id(),
        })
    );
    phone
        .state("the host accepting", |s| s.hosts == ["sat"])
        .await;
}

#[tokio::test]
async fn an_accept_from_a_view_the_primary_has_since_re_keyed_is_refused_as_key_changed() {
    let fake = fake_primary().await;
    let sat = start(
        fake.url(),
        "tok",
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
    );
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    let mut app = App::connect(&sat.socket).await;
    let (old, new) = (DeviceKey::new(), DeviceKey::new());

    fake.send_roster(vec![roster_entry("dev_rekey", "Phone", &old)]);
    let seen = app
        .wait_view("the device pending", |v| v.lists_pending("dev_rekey"))
        .await
        .pending_entry("dev_rekey");
    assert_eq!(
        (seen.fingerprint.as_str(), seen.key_id.as_str()),
        (old.fingerprint().as_str(), old.key_id().as_str())
    );

    // The primary re-keys the device between the view and the accept.
    fake.send_roster(vec![roster_entry("dev_rekey", "Phone", &new)]);
    let shown = app
        .wait_view("the new key", |v| {
            v.pending_entries
                .iter()
                .any(|e| e.device_id == "dev_rekey" && e.key_id == new.key_id())
        })
        .await
        .pending_entry("dev_rekey");
    // A view rendered after the re-key shows the new key, in both forms.
    assert_eq!(
        (shown.fingerprint.as_str(), shown.key_id.as_str()),
        (new.fingerprint().as_str(), new.key_id().as_str())
    );

    let stale = app.accept(&seen.device_id, &seen.key_id, true).await;
    assert_eq!(refusal(&stale), Some("key_changed"), "{stale:?}");
    assert!(sat.server.device_accepted("dev_rekey").is_none());

    // What the human is shown now can be accepted.
    let reply = app.accept(&shown.device_id, &shown.key_id, true).await;
    assert!(as_view(&reply).is_some_and(|v| v.lists_accepted("dev_rekey")));
    assert_eq!(
        sat.server.device_accepted("dev_rekey"),
        Some(AcceptedDevice {
            device_id: "dev_rekey".into(),
            key_id: new.key_id(),
        })
    );
}

#[tokio::test]
async fn an_acceptance_records_who_accepted_it_as_user_at_host() {
    let (primary, mut admin, sat, mut app) = primary_with_personal_sat().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    app.wait_pending(&phone).await;
    let reply = app.accept(&phone.id, &key.key_id(), true).await;

    let view = as_view(&reply).expect("the new view");
    let entry = &view.accepted_entries[0];
    assert_eq!(entry.key_id, key.key_id());
    let by = entry.accepted_by.as_deref().expect("who accepted it");
    let (user, host) = by.split_once('@').unwrap_or_else(|| panic!("{by:?}"));
    assert!(!user.is_empty() && !host.is_empty(), "{by:?}");

    // It is in the record on disk too, which is what an audit reads.
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(acceptance_file(&sat)).unwrap()).unwrap();
    let record = on_disk["accepted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["device_id"] == phone.id.as_str())
        .unwrap_or_else(|| panic!("no record in {on_disk}"));
    assert_eq!(record["accepted_by"], by);
    assert_eq!(record["key_id"], key.key_id().as_str());
}

// ── Act verbs from the network ───────────────────────────────────────────────

#[tokio::test]
async fn a_paired_phone_and_a_tcp_peer_cannot_raise_or_withdraw_act() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut meddler = Phone::new(&primary, "Meddler").await;
    let mut raised = Phone::new(&primary, "Raised").await;
    let mut holder = Phone::new(&primary, "Holder").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut holder, &key).await;
    holder.forget();
    raised.forget();
    meddler.forget();
    let raised_before = listed(&mut admin, &raised.id).await;
    let holder_before = listed(&mut admin, &holder.id).await;
    let meddler_before = listed(&mut admin, &meddler.id).await;
    assert_eq!(raised_before, (Some(ActTier::Watch), None, false));
    assert_eq!(
        holder_before,
        (Some(ActTier::Act), Some(key.fingerprint()), false)
    );

    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let attempts = [
        (raised.id.clone(), ActTierChange::Act),
        (meddler.id.clone(), ActTierChange::Act),
        (holder.id.clone(), ActTierChange::Watch),
        ("Holder".to_string(), ActTierChange::Watch),
    ];
    for (who, conn) in [
        ("a paired phone", &mut meddler.conn),
        ("a TCP peer", &mut tcp),
    ] {
        for (device, tier) in &attempts {
            conn.send(&ClientMsg::DeviceSetTier {
                request_id: request_id(),
                device: device.clone(),
                tier: *tier,
            })
            .await;
            // The first frame that answers it is the network refusal: not a
            // device list, an admin error or an offer.
            let answer = conn
                .next_matching("the answer", |m| {
                    matches!(
                        m,
                        ServerMsg::Error { .. }
                            | ServerMsg::Devices { .. }
                            | ServerMsg::DeviceAdminError { .. }
                            | ServerMsg::DeviceActOffer { .. }
                    )
                })
                .await;
            assert!(
                matches!(&answer, ServerMsg::Error { message }
                    if message.contains("requires_secure_connection")),
                "{who} sent {tier:?} for {device}: {answer:?}"
            );
        }
        conn.sync().await;
        assert!(
            conn.take_all().iter().all(|m| !matches!(
                m,
                ServerMsg::Devices { .. }
                    | ServerMsg::DeviceAdminError { .. }
                    | ServerMsg::DeviceActOffer { .. }
            )),
            "{who} was answered as an admin"
        );
    }

    // Nothing changed, and nobody was offered or told anything.
    assert_eq!(listed(&mut admin, &raised.id).await, raised_before);
    assert_eq!(listed(&mut admin, &holder.id).await, holder_before);
    assert_eq!(listed(&mut admin, &meddler.id).await, meddler_before);
    assert!(primary
        .registry
        .open_offer(&raised.id, Instant::now())
        .is_none());
    assert!(primary
        .registry
        .open_offer(&meddler.id, Instant::now())
        .is_none());
    for phone in [&mut raised, &mut holder, &mut meddler] {
        phone.conn.sync().await;
        let frames = phone.conn.take_all();
        assert!(
            frames
                .iter()
                .all(|m| !matches!(m, ServerMsg::DeviceActOffer { .. })),
            "{frames:#?}"
        );
        assert!(
            frames
                .iter()
                .filter_map(as_state)
                .all(|s| s.tier == ActTier::Watch || s.tier == ActTier::Act),
            "{frames:#?}"
        );
    }
    // The holder still holds Act, with the same key.
    assert_eq!(
        primary.registry.act_tier(&holder.id, Instant::now()),
        (ActTier::Act, Some(key.key_id()))
    );
}

// ── roster freshness, end to end ─────────────────────────────────────────────

/// A satellite on a hand-written primary that has accepted `dev_replay`, then
/// been told (roster 101) that the device is gone.
async fn satellite_that_accepted_then_lost_a_device() -> (FakePrimary, Sat, App, ActRosterEntry) {
    let fake = fake_primary().await;
    let sat = start(
        fake.url(),
        "tok",
        "sat",
        Egress::Personal,
        SatelliteAdmin::Full,
    );
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    let mut app = App::connect(&sat.socket).await;
    let key = DeviceKey::new();
    let entry = roster_entry("dev_replay", "Phone", &key);

    fake.send_roster_as("boot-a", 100, vec![entry.clone()]);
    app.wait_view("pending", |v| v.lists_pending("dev_replay"))
        .await;
    app.accept("dev_replay", &key.key_id(), true).await;
    assert!(sat.server.device_accepted("dev_replay").is_some());
    fake.wait_for_report_of("dev_replay", &key.key_id()).await;

    // The primary revokes the device: the next roster lists nothing.
    fake.send_roster_as("boot-a", 101, vec![]);
    Rig::wait_until("the satellite to stop accepting", || {
        sat.server.device_accepted("dev_replay").is_none()
    })
    .await;
    app.wait_view("nothing accepted", |v| v.accepted.is_empty())
        .await;
    (fake, sat, app, entry)
}

/// How many reports ever listed `device_id` as accepted.
fn reports_listing(fake: &FakePrimary, device_id: &str) -> usize {
    fake.reports()
        .iter()
        .filter(|r| r.iter().any(|(d, _)| d == device_id))
        .count()
}

/// Send a fresh roster that lists only a marker device, and wait until the
/// satellite's app shows it: every earlier frame has been handled by then.
async fn pass_a_marker(fake: &FakePrimary, app: &mut App, seq: u64) {
    let marker = roster_entry("dev_marker", "Marker", &DeviceKey::new());
    fake.send_roster_as("boot-a", seq, vec![marker]);
    app.next_matching("the marker roster applied", |m| {
        as_view(m).is_some_and(|v| v.lists_pending("dev_marker"))
    })
    .await;
}

#[tokio::test]
async fn a_replay_of_an_older_roster_does_not_give_a_revoked_device_its_acceptance_back() {
    let (fake, sat, mut app, entry) = satellite_that_accepted_then_lost_a_device().await;
    let reported = reports_listing(&fake, "dev_replay");
    app.inbox.retain(|m| as_view(m).is_none());

    // The roster from before the revoke, sent again.
    fake.send_roster_as("boot-a", 100, vec![entry]);
    pass_a_marker(&fake, &mut app, 102).await;

    assert!(sat.server.device_accepted("dev_replay").is_none());
    assert_eq!(
        reports_listing(&fake, "dev_replay"),
        reported,
        "the satellite reported the device accepted again"
    );
    assert!(
        app.inbox
            .iter()
            .filter_map(as_view)
            .all(|v| !v.lists_accepted("dev_replay")),
        "the operator app was shown the device accepted again"
    );
}

#[tokio::test]
async fn a_replay_after_the_uplink_drops_and_reconnects_is_refused_too() {
    let (fake, sat, mut app, entry) = satellite_that_accepted_then_lost_a_device().await;
    let subscribes = |f: &FakePrimary| {
        f.frames()
            .iter()
            .filter(|f| f["msg"]["type"] == "subscribe")
            .count()
    };
    let before = subscribes(&fake);
    fake.drop_connection();
    Rig::wait_until("the satellite to dial again", || {
        fake.hellos() >= 2 && subscribes(&fake) > before
    })
    .await;
    let reported = reports_listing(&fake, "dev_replay");
    app.inbox.retain(|m| as_view(m).is_none());

    // On the new connection the old roster arrives first, then a fresh one.
    fake.send_roster_as("boot-a", 100, vec![entry.clone()]);
    pass_a_marker(&fake, &mut app, 102).await;
    assert!(sat.server.device_accepted("dev_replay").is_none());
    assert_eq!(
        reports_listing(&fake, "dev_replay"),
        reported,
        "the satellite reported the device accepted again"
    );
    assert!(
        app.inbox
            .iter()
            .filter_map(as_view)
            .all(|v| !v.lists_accepted("dev_replay")),
        "the operator app was shown the device accepted again"
    );

    // A fresh roster that lists the device does bring the acceptance back.
    fake.send_roster_as("boot-a", 103, vec![entry]);
    Rig::wait_until("the fresh roster to apply", || {
        sat.server.device_accepted("dev_replay").is_some()
    })
    .await;
}

#[tokio::test]
async fn a_roster_from_another_primary_boot_inside_one_uplink_session_changes_nothing() {
    let (fake, sat, mut app, entry) = satellite_that_accepted_then_lost_a_device().await;
    app.inbox.retain(|m| as_view(m).is_none());

    // A foreign boot, even with a far higher sequence number.
    fake.send_roster_as("boot-b", 9_999_999, vec![entry]);
    pass_a_marker(&fake, &mut app, 102).await;
    assert!(sat.server.device_accepted("dev_replay").is_none());
    assert!(
        app.inbox
            .iter()
            .filter_map(as_view)
            .all(|v| !v.lists_accepted("dev_replay")),
        "a roster from another boot was applied"
    );
}

#[tokio::test]
async fn the_primary_numbers_its_rosters_upwards_and_a_restart_has_a_new_boot_and_higher_numbers() {
    let primary = Rig::new().await;
    let stamp = |m: ServerMsg| match m {
        ServerMsg::DeviceActRoster { boot, seq, .. } => (boot, seq),
        other => panic!("not a roster: {other:?}"),
    };
    let stamps: Vec<(String, u64)> = (0..5).map(|_| stamp(primary.hub.roster_msg())).collect();
    let (boot, last) = stamps.last().cloned().unwrap();
    assert!(!boot.is_empty());
    assert!(
        stamps.iter().all(|(b, _)| *b == boot),
        "one boot: {stamps:?}"
    );
    assert!(
        stamps.windows(2).all(|w| w[0].1 < w[1].1),
        "strictly increasing: {stamps:?}"
    );

    // A restarted primary: a new hub, a little later by the wall clock.
    Rig::wait_until("the clock to move past the last sequence", || {
        chrono::Utc::now().timestamp_millis() as u64 > last + 1
    })
    .await;
    let dir = TempDir::new().unwrap();
    let registry = Arc::new(
        nostromo::ipc::devices::DeviceRegistry::load(dir.path().join("devices.json")).unwrap(),
    );
    let restarted = nostromo::ipc::device_hub::DeviceHub::new(
        registry,
        Duration::from_secs(300),
        "127.0.0.1".into(),
        1,
    );
    let (new_boot, new_seq) = stamp(restarted.roster_msg());
    assert_ne!(new_boot, boot, "a restart is a new boot");
    assert!(
        new_seq > last,
        "a restart goes on above where the last run got to: {new_seq} <= {last}"
    );
}

#[tokio::test]
async fn every_roster_the_primary_sends_a_personal_satellite_is_numbered_above_the_last() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut personal = raw_sat(
        &primary,
        "sat2",
        Egress::Personal,
        SatelliteAdmin::RevokeOnly,
    )
    .await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    withdraw(&mut admin, &phone.id).await;
    phone.state("Watch", |s| s.tier == ActTier::Watch).await;
    personal.settle().await;

    let rosters: Vec<(String, u64)> = personal
        .roster_frames()
        .iter()
        .map(|f| {
            (
                f["msg"]["boot"].as_str().expect("a boot").to_string(),
                f["msg"]["seq"].as_u64().expect("a seq"),
            )
        })
        .collect();
    assert!(
        rosters.len() >= 3,
        "one on connect, one per change: {rosters:?}"
    );
    assert!(
        rosters.iter().all(|(b, _)| *b == rosters[0].0),
        "{rosters:?}"
    );
    assert!(
        rosters.windows(2).all(|w| w[0].1 < w[1].1),
        "strictly increasing: {rosters:?}"
    );
}

// ── `nostromo device act`: how a raise ends, as the operator reads it ─────────

use nostromo::device_cli;

/// A `Write` the test can read while the command is still running.
#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Shared {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// Start `device act <who>` against the daemon at `socket`, and wait until it
/// has raised (it prints `Raised:`). The running command and what it prints.
async fn run_act_at(socket: &Path, who: &str) -> (tokio::task::JoinHandle<i32>, Shared) {
    let client = nostromo::ipc::DaemonClient::connect(socket)
        .await
        .expect("connect to the daemon");
    let out = Shared::default();
    let printed = out.clone();
    let who = who.to_string();
    let command = tokio::spawn(async move {
        let mut out = out;
        device_cli::act(&client, &who, &mut out)
            .await
            .expect("device act ran")
    });
    let started = Instant::now();
    while !printed.text().contains("Raised:") {
        assert!(
            started.elapsed() < READ_TIMEOUT,
            "no raise printed: {:?}",
            printed.text()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (command, printed)
}

async fn run_act(primary: &Rig, who: &str) -> (tokio::task::JoinHandle<i32>, Shared) {
    run_act_at(&primary.socket_path, who).await
}

/// The exit code once the command has ended; what it had printed if it does not.
async fn ended(command: tokio::task::JoinHandle<i32>, printed: &Shared) -> i32 {
    tokio::time::timeout(READ_TIMEOUT, command)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "`device act` was still waiting {READ_TIMEOUT:?} after the raise ended; it had printed: {:?}",
                printed.text()
            )
        })
        .expect("the command did not panic")
}

/// The next offer the phone is sent.
async fn next_offer(phone: &mut Phone) -> Offer {
    offer_in(&[phone
        .conn
        .next_matching("the Act offer", |m| {
            matches!(m, ServerMsg::DeviceActOffer { .. })
        })
        .await])
    .unwrap()
}

/// Which of the four endings' lines `text` carries.
fn endings_in(text: &str) -> Vec<&'static str> {
    [
        ("contested", device_cli::ACT_CONTESTED_LINE),
        ("bad proofs", device_cli::ACT_BAD_PROOFS_LINE),
        ("lapsed", device_cli::ACT_LAPSED_LINE),
        ("cancelled", device_cli::ACT_CANCELLED_LINE),
    ]
    .into_iter()
    .filter(|(_, line)| text.contains(line))
    .map(|(name, _)| name)
    .collect()
}

#[tokio::test]
async fn device_act_prints_the_confirmed_line_with_the_sixteen_digit_fingerprint() {
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let (command, printed) = run_act(&primary, "Phone").await;
    let offer = next_offer(&mut phone).await;
    phone.confirm(&key, &offer).await;

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_OK);
    let text = printed.text();
    assert!(
        text.contains(&device_cli::act_confirmed_line(
            "Phone",
            Some(&key.fingerprint())
        )),
        "{text}"
    );
    assert!(text.contains(&key.fingerprint()), "{text}");
    assert_sixteen_hex_digits(&key.fingerprint(), "the test's own arithmetic");
    assert_eq!(endings_in(&text), Vec::<&str>::new(), "{text}");
}

#[tokio::test]
async fn device_act_says_three_bad_proofs_voided_the_raise() {
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let (command, printed) = run_act(&primary, "Phone").await;
    let offer = next_offer(&mut phone).await;
    for _ in 0..3 {
        phone
            .send_confirm(&offer.grant_id, &key.public_b64(), "AAAA")
            .await;
    }

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    let text = printed.text();
    assert!(text.contains(device_cli::ACT_BAD_PROOFS_LINE), "{text}");
    assert_eq!(endings_in(&text), ["bad proofs"], "{text}");
    assert!(!text.contains("Confirmed"), "{text}");
}

/// The frames `admin` read after `mark`, as JSON.
fn frames_after(admin: &Conn, mark: usize) -> Vec<Value> {
    admin.raw[mark..]
        .iter()
        .map(|t| serde_json::from_str(t).unwrap())
        .collect()
}

/// Where in `frames` a broadcast `DeviceAdminError` with `reason` is, and where the
/// first device list showing `device_id` on Watch is.
fn reason_and_watch_list(frames: &[Value], reason: &str, device_id: &str) -> (usize, usize) {
    let why = frames
        .iter()
        .position(|f| {
            f["type"] == "device_admin_error" && f["request_id"] == "" && f["reason"] == reason
        })
        .unwrap_or_else(|| panic!("no broadcast {reason}: {frames:#?}"));
    let back_on_watch = frames
        .iter()
        .position(|f| {
            f["type"] == "devices"
                && f["devices"].as_array().is_some_and(|d| {
                    d.iter()
                        .any(|d| d["id"] == device_id && d["tier"] == "watch")
                })
        })
        .unwrap_or_else(|| panic!("no list with the device on Watch: {frames:#?}"));
    (why, back_on_watch)
}

#[tokio::test]
async fn three_bad_proofs_are_announced_to_admin_clients_before_the_list_shows_the_device_back_on_watch(
) {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let key = DeviceKey::new();
    let offer = raise_for(&mut admin, &mut phone).await;
    admin.sync().await;
    admin.take_all();
    let mark = admin.raw.len();

    for _ in 0..3 {
        phone
            .send_confirm(&offer.grant_id, &key.public_b64(), "AAAA")
            .await;
    }
    admin
        .next_matching("the bad-proofs notice", |m| {
            refusal(m) == Some("act_bad_proofs")
        })
        .await;
    admin.sync().await;
    let frames = frames_after(&admin, mark);
    let (why, watch) = reason_and_watch_list(&frames, "act_bad_proofs", &phone.id);
    assert!(why < watch, "{frames:#?}");
}

#[tokio::test]
async fn a_second_key_is_announced_to_admin_clients_before_the_list_shows_the_device_back_on_watch()
{
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let (first, second) = (DeviceKey::new(), DeviceKey::new());
    let offer = grant_act(&mut admin, &mut phone, &first).await;
    admin.sync().await;
    admin.take_all();
    let mark = admin.raw.len();

    phone.confirm(&second, &offer).await;
    admin
        .next_matching("the contested notice", |m| {
            refusal(m) == Some("act_contested")
        })
        .await;
    admin.sync().await;
    let frames = frames_after(&admin, mark);
    let (why, watch) = reason_and_watch_list(&frames, "act_contested", &phone.id);
    assert!(why < watch, "{frames:#?}");
}

#[tokio::test]
async fn device_act_says_so_when_another_client_withdraws_the_raise() {
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, "Phone").await;
    let (command, printed) = run_act(&primary, "Phone").await;
    next_offer(&mut phone).await;

    // `nostromo device watch` from another terminal.
    let other = nostromo::ipc::DaemonClient::connect(&primary.socket_path)
        .await
        .unwrap();
    let mut said = Shared::default();
    assert_eq!(
        device_cli::watch(&other, "Phone", &mut said).await.unwrap(),
        device_cli::EXIT_OK
    );

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    let text = printed.text();
    assert_eq!(endings_in(&text), ["cancelled"], "{text}");
    assert!(!text.contains("Confirmed"), "{text}");
}

#[tokio::test]
async fn device_act_ends_with_a_failure_and_never_a_false_reason_when_the_daemon_lapses_the_raise()
{
    // The command computes its own deadline from the ten-minute lifetime, so a
    // raise the daemon lapses after 300 ms (the test's shortened lifetime) ends
    // far from it: the line printed is the withdraw-or-revoke one. A lapse at
    // the real deadline cannot be waited for here; `RaiseEnd::classify` is
    // covered at the boundary in the unit tests.
    let primary = Rig::new().await;
    primary
        .registry
        .set_act_raise_ttl(Duration::from_millis(300));
    let _phone = Phone::new(&primary, "Phone").await;
    let (command, printed) = run_act(&primary, "Phone").await;

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    let text = printed.text();
    let said = endings_in(&text);
    assert_eq!(said.len(), 1, "exactly one ending: {text}");
    assert!(
        said == ["lapsed"] || said == ["cancelled"],
        "a lapse is never reported as a contest or bad proofs: {text}"
    );
    assert!(!text.contains("Confirmed"), "{text}");
}

// A real daemon cannot show the CLI a contest: the first key's confirm already
// shows the device on Act, and the command exits `Confirmed` before a second
// key can void it. The contested ending is reached only when the command misses
// that frame, so it is checked against a daemon that says what the real one
// says in the real order (see the ordering test above).

/// A stand-in daemon for `device act`: it greets the client, answers the raise
/// with the device pending, and then says whatever the test tells it to.
struct ScriptedDaemon {
    socket: PathBuf,
    say: tokio::sync::mpsc::UnboundedSender<ServerMsg>,
    _tmp: TempDir,
}

fn stub_device(tier: ActTier) -> DeviceSummary {
    DeviceSummary {
        tier: Some(tier),
        act_key_fingerprint: None,
        last_transport: None,
        token_secured: false,
        old_token_seen_at: None,
        client_build: None,
        id: "dev_stub".into(),
        name: "Phone".into(),
        kind: DeviceKind::Iphone,
        paired_at: chrono::Utc::now(),
        last_seen_at: None,
        connected: true,
        revoked_at: None,
        revoked_by: None,
        admin: None,
        egress: None,
    }
}

fn stub_list(tier: ActTier) -> ServerMsg {
    ServerMsg::Devices {
        devices: vec![stub_device(tier)],
        hosts: vec![],
    }
}

fn stub_error(reason: &str) -> ServerMsg {
    ServerMsg::DeviceAdminError {
        request_id: String::new(),
        reason: reason.to_string(),
    }
}

async fn scripted_daemon() -> ScriptedDaemon {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("stub.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (say, mut said) = tokio::sync::mpsc::unbounded_channel::<ServerMsg>();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (frames_tx, mut frames) = tokio::sync::mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Ok(bytes) = read_frame(&mut reader).await {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    let _ = frames_tx.send(v);
                }
            }
        });
        let welcome = json!({"type": "welcome", "protocol_version": PROTOCOL_VERSION,
            "daemon_pid": 1, "features": []});
        loop {
            tokio::select! {
                Some(frame) = frames.recv() => match frame["type"].as_str() {
                    Some("hello") => {
                        write_frame(&mut writer, welcome.to_string().as_bytes()).await.unwrap();
                    }
                    Some("device_set_tier") => {
                        let list = serde_json::to_vec(&stub_list(ActTier::Pending)).unwrap();
                        write_frame(&mut writer, &list).await.unwrap();
                    }
                    _ => {}
                },
                Some(msg) = said.recv() => {
                    write_frame(&mut writer, &serde_json::to_vec(&msg).unwrap()).await.unwrap();
                }
                else => break,
            }
        }
    });
    ScriptedDaemon {
        socket,
        say,
        _tmp: tmp,
    }
}

#[tokio::test]
async fn device_act_says_two_devices_answered_when_the_daemon_says_so_before_the_list() {
    let daemon = scripted_daemon().await;
    let (command, printed) = run_act_at(&daemon.socket, "Phone").await;
    daemon.say.send(stub_error("act_contested")).unwrap();
    daemon.say.send(stub_list(ActTier::Watch)).unwrap();

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    assert_eq!(
        endings_in(&printed.text()),
        ["contested"],
        "{}",
        printed.text()
    );
}

#[tokio::test]
async fn device_act_says_bad_proofs_when_the_daemon_says_so_before_the_list() {
    let daemon = scripted_daemon().await;
    let (command, printed) = run_act_at(&daemon.socket, "Phone").await;
    daemon.say.send(stub_error("act_bad_proofs")).unwrap();
    daemon.say.send(stub_list(ActTier::Watch)).unwrap();

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    assert_eq!(
        endings_in(&printed.text()),
        ["bad proofs"],
        "{}",
        printed.text()
    );
}

#[tokio::test]
async fn a_contest_about_another_device_does_not_become_this_raises_reason() {
    let daemon = scripted_daemon().await;
    let (command, printed) = run_act_at(&daemon.socket, "Phone").await;
    // Another phone's raise was contested; ours is still open ...
    daemon.say.send(stub_error("act_contested")).unwrap();
    daemon.say.send(stub_list(ActTier::Pending)).unwrap();
    // ... and then ours is withdrawn.
    daemon.say.send(stub_list(ActTier::Watch)).unwrap();

    assert_eq!(ended(command, &printed).await, device_cli::EXIT_FAILED);
    assert_eq!(
        endings_in(&printed.text()),
        ["cancelled"],
        "{}",
        printed.text()
    );
}

// ── an Apple Watch is raised to Act as a phone is ─────────────────────────────
//
// A watch cannot open a WebSocket, so its half of the grant is driven at the
// hub: what the hub sends the watch arrives on a channel, and the watch's
// confirm is handed to the hub as the paired peer it would be.

struct Watch {
    id: String,
    name: String,
    frames: mpsc::UnboundedReceiver<ServerMsg>,
    _guard: SenderGuard,
}

impl Watch {
    fn new(primary: &Rig) -> Watch {
        let r = primary
            .registry
            .redeem("Rivera Watch", DeviceKind::Watch, None, None)
            .expect("a watch record");
        let (tx, frames) = mpsc::unbounded_channel();
        let guard = primary.hub.attach_sender(&r.device_id, tx);
        Watch {
            id: r.device_id,
            name: r.name,
            frames,
            _guard: guard,
        }
    }

    async fn next(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let m = self.frames.recv().await.expect("the hub kept the channel");
                if pred(&m) {
                    return m;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {what}"))
    }

    async fn offer(&mut self) -> Offer {
        match self
            .next("the Act offer", |m| {
                matches!(m, ServerMsg::DeviceActOffer { .. })
            })
            .await
        {
            ServerMsg::DeviceActOffer {
                grant_id,
                challenge,
                expires_at,
            } => Offer {
                grant_id,
                challenge,
                expires_at,
            },
            _ => unreachable!(),
        }
    }

    async fn state(&mut self, what: &str, pred: impl Fn(&State) -> bool) -> State {
        let m = self
            .next(what, |m| as_state(m).is_some_and(|s| pred(&s)))
            .await;
        as_state(&m).unwrap()
    }

    /// The watch's confirm, as the hub gets it from the paired peer.
    fn confirm(&self, primary: &Rig, key: &DeviceKey, offer: &Offer) {
        let sig = key.proof_for(&self.id, &offer.grant_id, &offer.challenge);
        let (reply, _unread) = mpsc::unbounded_channel();
        let done = primary.hub.act_dispatch(
            &ClientMsg::DeviceActConfirm {
                grant_id: offer.grant_id.clone(),
                public_key: key.public_b64(),
                signature: sig,
            },
            PeerTrust::Paired,
            Some(&self.id),
            "watch-conn",
            &reply,
        );
        assert_eq!(done, Dispatched::Handled);
    }
}

async fn raise_device(admin: &mut Conn, device: &str) -> String {
    let rid = request_id();
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: rid.clone(),
            device: device.to_string(),
            tier: ActTierChange::Act,
        })
        .await;
    rid
}

#[tokio::test]
async fn a_watch_raised_by_name_or_by_id_is_offered_the_grant_for_ten_minutes() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut watch = Watch::new(&primary);

    for (how, device) in [("by name", watch.name.clone()), ("by id", watch.id.clone())] {
        raise_device(&mut admin, &device).await;
        let offer = watch.offer().await;
        let left = offer.expires_at - chrono::Utc::now();
        assert!(
            left > chrono::Duration::minutes(9) && left <= chrono::Duration::minutes(10),
            "{how}: a raise waits ten minutes for the device, not {left}"
        );
        watch.state("pending", |s| s.tier == ActTier::Pending).await;
        let (tier, _, _) = listed(&mut admin, &watch.id).await;
        assert_eq!(tier, Some(ActTier::Pending), "{how}");
        withdraw(&mut admin, &watch.id).await;
        watch.state("Watch", |s| s.tier == ActTier::Watch).await;
    }
    // Neither raise was refused as "not a device".
    admin.sync().await;
    assert!(
        admin
            .take_all()
            .iter()
            .all(|m| refusal(m) != Some("not_a_device")),
        "a watch is a device that may hold Act"
    );
}

#[tokio::test]
async fn a_watch_that_confirms_with_its_key_is_on_act_and_the_roster_says_it_is_a_watch() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut watch = Watch::new(&primary);
    let key = DeviceKey::new();

    raise_device(&mut admin, &watch.id).await;
    let offer = watch.offer().await;
    assert!(
        primary.registry.act_roster().is_empty(),
        "a raise grants nothing"
    );
    watch.confirm(&primary, &key, &offer);

    let acted = watch.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(acted.key_id, Some(key.key_id()));
    let (tier, fingerprint, revoked) = listed(&mut admin, &watch.id).await;
    assert_eq!(tier, Some(ActTier::Act));
    assert_eq!(fingerprint, Some(key.fingerprint()));
    assert!(!revoked);
    let (devices, _) = admin.device_list().await;
    assert_eq!(
        devices.iter().find(|d| d.id == watch.id).map(|d| d.kind),
        Some(DeviceKind::Watch)
    );
    let roster = primary.registry.act_roster();
    assert_eq!(roster.len(), 1, "{roster:?}");
    assert_eq!(roster[0].device_id, watch.id);
    assert_eq!(roster[0].kind, DeviceKind::Watch);
    assert_eq!(roster[0].key_id, key.key_id());
    assert!(record_holds_act(&primary, &watch.id));
}

#[tokio::test]
async fn a_second_different_key_on_a_watch_voids_the_grant() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut watch = Watch::new(&primary);
    let (first, second) = (DeviceKey::new(), DeviceKey::new());

    raise_device(&mut admin, &watch.id).await;
    let offer = watch.offer().await;
    watch.confirm(&primary, &first, &offer);
    watch.state("Act", |s| s.tier == ActTier::Act).await;

    watch.confirm(&primary, &second, &offer);
    let voided = watch
        .state("the contest", |s| s.alert == Some(ActAlert::Contested))
        .await;
    assert_eq!((voided.tier, voided.key_id), (ActTier::Watch, None));
    assert!(primary.registry.act_roster().is_empty());
    assert!(!record_holds_act(&primary, &watch.id));
    let (tier, fingerprint, _) = listed(&mut admin, &watch.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Watch), None));
}

#[tokio::test]
async fn withdrawing_or_revoking_a_watch_on_act_takes_it_off_the_roster() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut withdrawn = Watch::new(&primary);
    let mut revoked = Watch::new(&primary);
    let key = DeviceKey::new();

    for watch in [&mut withdrawn, &mut revoked] {
        raise_device(&mut admin, &watch.id).await;
        let offer = watch.offer().await;
        watch.confirm(&primary, &key, &offer);
        watch.state("Act", |s| s.tier == ActTier::Act).await;
    }
    assert_eq!(primary.registry.act_roster().len(), 2);

    withdraw(&mut admin, &withdrawn.id).await;
    withdrawn.state("Watch", |s| s.tier == ActTier::Watch).await;
    let ids: Vec<String> = primary
        .registry
        .act_roster()
        .into_iter()
        .map(|e| e.device_id)
        .collect();
    assert_eq!(
        ids,
        vec![revoked.id.clone()],
        "only the other watch is left"
    );
    assert!(!record_holds_act(&primary, &withdrawn.id));

    let answer = admin.revoke(&revoked.id).await;
    assert!(
        matches!(answer, ServerMsg::DeviceRevoked { .. }),
        "{answer:?}"
    );
    assert!(primary.registry.act_roster().is_empty());
    let (tier, fingerprint, is_revoked) = listed(&mut admin, &revoked.id).await;
    assert!(is_revoked);
    assert_ne!(tier, Some(ActTier::Act));
    assert_eq!(fingerprint, None);
    assert!(!record_holds_act(&primary, &revoked.id));
}

#[tokio::test]
async fn a_watch_raise_that_is_never_confirmed_grants_nothing() {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let watch = Watch::new(&primary);
    raise_device(&mut admin, &watch.id).await;
    let (tier, fingerprint, _) = listed(&mut admin, &watch.id).await;
    assert_eq!((tier, fingerprint), (Some(ActTier::Pending), None));
    assert!(primary.registry.act_roster().is_empty());
    assert!(!record_holds_act(&primary, &watch.id));
}
