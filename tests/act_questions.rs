//! The device **Act tier, slice 3**: answering questions, the stall card, the
//! per-focus switch and presence, from outside the daemon.
//!
//! A phone that holds Act and was accepted on a satellite may answer that Mac's
//! own multiple-choice question, and is told (read-only) when a tool-permission
//! prompt waits on the Mac and how it ended. It can never answer such a prompt.
//! These tests drive the real thing end to end, as `tests/act_send.rs` does:
//!
//! * a real primary (the ws rig) with a paired phone on Act, a real personal
//!   satellite (`bind_uplink`) and that satellite's operator app, all over their
//!   sockets;
//! * a hermetic fake `claude` CLI behind the satellite's focus
//!   (`tests/support/fake_claude_perm.py`): `FIXTURE:<name>` makes it ask the
//!   daemon for a permission (`tests/fixtures/approvals/act_*.json`: a single
//!   question, a multi-select question, Bash prompts) and `TRANSCRIPT:<path>`
//!   makes it print a `CONFIRM:` card; everything the daemon writes to its
//!   stdin is logged, so a test can say exactly what the CLI was told;
//! * the satellite has a real approval broker, and its operator app is the
//!   presenter that answers (or refuses) held requests.
//!
//! The device's signature is written out here independently of the daemon: the
//! canonical bytes are
//! `"nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{body_sha256}"`
//! with `body_sha256` the base64url (no padding) SHA-256 of the body; an
//! answer's body is `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
//!
//! Every wait is on a frame or a condition. The one real sleep is where a
//! negative ("nothing else arrived") needs a moment to be true.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use nostromo::approvals::audit::AuditLog;
use nostromo::approvals::broker::{ApprovalBroker, BrokerParts};
use nostromo::approvals::guard::{PaneInfo, PaneProbe, ProbeError, TmuxSocket};
use nostromo::approvals::request::{AskRule, SettingsSource};
use nostromo::approvals::wire::{
    AnswerRefusal, ApprovalDecision, ApprovalRequestWire, DecisionKind, QuestionAnswer,
};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::act::{
    ActProof, ActRefusal, ActRosterEntry, ActState, ActTier, ActTierChange, ActivityEntry,
};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{
    ClientMsg, HelloRole, HostUnavailableReason, PermissionDecision, QuestionState, ServerMsg,
    StallState, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::{SentFrom, SessionState, Turn, TurnBlock, TurnDelta};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::{TcpStream, UnixStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

const TAG: &str = "cody-1";
const HOST: &str = "sat";
const PHONE: &str = "Rivera iPhone";
const Q_DB: &str = "Which database should we use?";
const SECRET_A: &str = "ghp_Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf";
const SECRET_B: &str = "sk-live-9f8e7d6c5b4a3210fedcba9876543210";

// ── test doubles for the satellite's broker ───────────────────────────────────

/// tmux as the guard sees it: nothing.
struct NoTmux;

impl PaneProbe for NoTmux {
    fn pane(&self, _socket: &TmuxSocket, _target: &str) -> Result<Option<PaneInfo>, ProbeError> {
        Ok(None)
    }

    fn all_panes(&self, _socket: &TmuxSocket) -> Result<Vec<PaneInfo>, ProbeError> {
        Ok(Vec::new())
    }

    fn subtree_args(&self, _pid: u32) -> Result<Vec<String>, ProbeError> {
        Ok(Vec::new())
    }

    fn servers(&self, _extra_dirs: &[PathBuf]) -> Result<Vec<TmuxSocket>, ProbeError> {
        Ok(vec![TmuxSocket::Default])
    }
}

struct NoRules;

impl SettingsSource for NoRules {
    fn ask_rules(&self, _cwd: Option<&Path>) -> Vec<AskRule> {
        Vec::new()
    }
}

// ── a satellite (modelled on act_grant.rs) ────────────────────────────────────

struct Sat {
    server: Server,
    socket: PathBuf,
    session_mgr: Arc<Mutex<SessionManager>>,
    /// The satellite's approval broker: what a held request is, as the Mac sees it.
    broker: ApprovalBroker,
    tmp: TempDir,
}

fn setup_for(
    name: &str,
    url: String,
    token_path: PathBuf,
    egress: Egress,
    share_transcripts: bool,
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
            device_admin: SatelliteAdmin::Full,
            share_transcripts,
            pin: None,
        },
        phi_repos: vec!["admin-portal".into(), "referral-monitor".into()],
    }
}

/// A satellite dialing `url`.
fn start(url: String, token: &str, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let broker = ApprovalBroker::new(
        AuditLog::open(&tmp.path().join("approvals")).unwrap(),
        BrokerParts {
            probe: Arc::new(|| Box::new(NoTmux)),
            settings: Arc::new(NoRules),
            ..BrokerParts::system()
        },
    );
    let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
    mgr.configure_approvals(broker.clone());
    let session_mgr = Arc::new(Mutex::new(mgr));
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
        setup_for(name, url, token_path, egress, share_transcripts),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        decisions,
    );
    Sat {
        server,
        socket,
        session_mgr,
        broker,
        tmp,
    }
}

/// Enrol `name` on the primary and start a satellite dialing it.
async fn join(primary: &Rig, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    let r = primary
        .registry
        .redeem_with_egress(
            name,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(egress),
            None,
        )
        .expect("a satellite record");
    let sat = start(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        share_transcripts,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    sat
}

/// Where a satellite keeps its Device activity log (beside its tag key).
fn sat_log(sat: &Sat) -> PathBuf {
    sat.tmp.path().join("device-activity.jsonl")
}

/// Where the primary keeps its own (beside the device registry).
fn primary_log(primary: &Rig) -> PathBuf {
    primary
        .registry_path
        .parent()
        .unwrap()
        .join("device-activity.jsonl")
}

fn raw_log(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn entries_of(path: &Path) -> Vec<ActivityEntry> {
    raw_log(path)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("a bad log line ({e}): {l}")))
        .collect()
}

/// Lines that say an action was received (a durable record made before a
/// session is touched): none must exist for something that was refused.
fn received_lines(path: &Path) -> Vec<ActivityEntry> {
    entries_of(path)
        .into_iter()
        .filter(|e| e.result == Some(ActState::Received))
        .collect()
}

fn real_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

// ── the fake CLI behind a focus ───────────────────────────────────────────────

/// Ends a satellite's sessions and forgets the fake `claude` when the world
/// ends, however it ends (the primary rig's exclusive environment lock is still
/// held then).
struct SatelliteSessions(Arc<Mutex<SessionManager>>);

impl Drop for SatelliteSessions {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown();
        std::env::remove_var(CLAUDE_BIN_ENV);
    }
}

/// An idle session of the hermetic fake `claude` under `tag` on `sat`. Returns
/// the directory the fake logs into. Needs the environment to be this test's own
/// (a sessions rig).
fn spawn_fake_session(sat: &Sat, tag: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = sat.tmp.path().join(format!("fake-{tag}"));
    std::fs::create_dir_all(&fake_dir).unwrap();
    let wrapper = fake_dir.join("claude");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
            fake_dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(CLAUDE_BIN_ENV, &wrapper);
    let work = sat.tmp.path().join(format!("work-{tag}"));
    std::fs::create_dir_all(&work).unwrap();
    sat.session_mgr
        .lock()
        .unwrap()
        .spawn_session(
            tag.into(),
            "cody".into(),
            "View".into(),
            Some(work),
            None,
            false,
        )
        .expect("the session starts");
    fake_dir
}

fn focus_json(tag: &str, path: &str) -> nostromo::ipc::protocol::FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": "x", "agent_name": "cody", "is_built_in": false,
        "project_path": path,
    }))
    .unwrap()
}

/// Tell the satellite's daemon which focuses exist and where their projects
/// live: the authority on which tags are open to devices.
fn open_registry(sat: &Sat, focuses: &[(&str, &str)]) {
    sat.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(focuses.iter().map(|(t, p)| focus_json(t, p)).collect());
}

fn stdin_frames(fake_dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(fake_dir.join("stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

/// Everything the fake CLI read on stdin as user messages' text, in order,
/// exactly as written: a device's message has the daemon's `<nostromo-note>`
/// (the "Sent from" line) in front of it.
fn raw_user_texts(fake_dir: &Path) -> Vec<String> {
    stdin_frames(fake_dir)
        .into_iter()
        .filter(|f| f["type"] == "user")
        .map(|f| {
            f["message"]["content"]
                .as_str()
                .unwrap_or_else(|| panic!("a user frame that is not plain text: {f}"))
                .to_string()
        })
        .collect()
}

/// [`raw_user_texts`] with the daemon's note removed: what the sender typed.
fn user_texts(fake_dir: &Path) -> Vec<String> {
    raw_user_texts(fake_dir)
        .iter()
        .map(|t| nostromo::ipc::stream_json::strip_nostromo_note(t).to_string())
        .collect()
}

/// How many interrupt control requests the fake CLI read.
fn interrupts(fake_dir: &Path) -> usize {
    stdin_frames(fake_dir)
        .iter()
        .filter(|f| f["type"] == "control_request" && f["request"]["subtype"] == "interrupt")
        .count()
}

fn typed(tag: &str, text: &str) -> ClientMsg {
    ClientMsg::SessionSend {
        tag: tag.into(),
        text: text.into(),
        images: Vec::new(),
        client_ref: None,
    }
}

fn started(m: &ServerMsg) -> Option<Turn> {
    match m {
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::TurnStarted { turn },
            ..
        } => Some(turn.clone()),
        _ => None,
    }
}

/// The next turn a local attach sees start.
async fn next_started(c: &mut Conn) -> Turn {
    let m = c
        .next_matching("a turn to start", |m| started(m).is_some())
        .await;
    started(&m).unwrap()
}

async fn next_completed(c: &mut Conn) {
    c.next_matching("a turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;
}

async fn next_idle(c: &mut Conn) {
    c.next_matching("the session to be idle", |m| {
        matches!(
            m,
            ServerMsg::SessionState {
                state: SessionState::Idle,
                ..
            }
        )
    })
    .await;
}

/// Forget what a freshly attached connection was sent when it attached.
async fn forget_attach_frames(c: &mut Conn) {
    c.sync().await;
    c.take_all();
}

// ── a device's key, and the contract's arithmetic ─────────────────────────────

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

    /// base64url of the DER ECDSA P-256/SHA-256 signature of `msg`.
    fn sign(&self, msg: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, msg).unwrap().as_ref())
    }

    /// A valid proof of this key for the Act grant, as `device_id` would send it.
    fn grant_proof(&self, device_id: &str, grant_id: &str, challenge: &str) -> String {
        self.sign(
            format!(
                "nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{}",
                self.key_id()
            )
            .as_bytes(),
        )
    }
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

/// A lowercase UUID v4, as an action id must be.
fn fresh_action_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// base64url (no padding) of SHA-256(`body`).
fn body_sha256(body: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(body))
}

/// The bytes a device signs for one action.
fn canonical(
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
        body_sha256(body)
    )
    .into_bytes()
}

/// A device signing actions as `device_id` with `key`.
struct Signer<'k> {
    key: &'k DeviceKey,
    device_id: String,
}

impl<'k> Signer<'k> {
    fn new(key: &'k DeviceKey, device_id: &str) -> Self {
        Self {
            key,
            device_id: device_id.to_string(),
        }
    }

    /// A proof for `kind` and `body`, signed for exactly `host` and `tag`.
    fn proof(
        &self,
        kind: &str,
        host: &str,
        tag: &str,
        body: &[u8],
        action_id: &str,
        created_at_ms: u64,
    ) -> ActProof {
        ActProof {
            action_id: action_id.to_string(),
            created_at_ms,
            sig: self.key.sign(&canonical(
                kind,
                &self.device_id,
                host,
                tag,
                action_id,
                created_at_ms,
                body,
            )),
        }
    }

    /// A message to `tag` on `host`, made at `at_ms`, under a new action id.
    fn send(&self, host: &str, tag: &str, text: &str, at_ms: u64) -> ClientMsg {
        let id = fresh_action_id();
        ClientMsg::DeviceActSend {
            host: host.into(),
            tag: tag.into(),
            text: text.into(),
            proof: self.proof("send", host, tag, text.as_bytes(), &id, at_ms),
            images: vec![],
        }
    }

    /// A Stop of `tag` on `host` (of `turn_id` only, when it names one).
    fn stop(&self, host: &str, tag: &str, turn_id: Option<&str>, at_ms: u64) -> ClientMsg {
        let id = fresh_action_id();
        let body = turn_id.unwrap_or_default();
        ClientMsg::DeviceActStop {
            host: host.into(),
            tag: tag.into(),
            turn_id: turn_id.map(str::to_string),
            proof: self.proof("stop", host, tag, body.as_bytes(), &id, at_ms),
        }
    }
}

struct State {
    tier: ActTier,
    key_id: Option<String>,
    hosts: Vec<String>,
}

fn as_state(m: &ServerMsg) -> Option<State> {
    match m {
        ServerMsg::DeviceActState {
            tier,
            key_id,
            hosts_accepted,
            ..
        } => Some(State {
            tier: *tier,
            key_id: key_id.clone(),
            hosts: hosts_accepted.clone(),
        }),
        _ => None,
    }
}

struct Offer {
    grant_id: String,
    challenge: String,
}

struct Phone {
    id: String,
    name: String,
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
            name: minted.name,
            token: minted.token,
            conn,
        }
    }

    /// Another connection of the same phone (same credential).
    async fn second_connection(&self, primary: &Rig) -> Phone {
        Phone {
            id: self.id.clone(),
            name: self.name.clone(),
            token: self.token.clone(),
            conn: primary.device(&self.token, &[], vec![]).await,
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

    async fn confirm(&mut self, key: &DeviceKey, offer: &Offer) {
        let sig = key.grant_proof(&self.id, &offer.grant_id, &offer.challenge);
        self.conn
            .send(&ClientMsg::DeviceActConfirm {
                grant_id: offer.grant_id.clone(),
                public_key: key.public_b64(),
                signature: sig,
            })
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
            ..
        } => Offer {
            grant_id,
            challenge,
        },
        _ => unreachable!(),
    }
}

/// Raise, confirm with `key`, and wait for the phone to hear it is on Act.
async fn grant_act(admin: &mut Conn, phone: &mut Phone, key: &DeviceKey) {
    let offer = raise_for(admin, phone).await;
    phone.confirm(key, &offer).await;
    let state = phone.state("Act", |s| s.tier == ActTier::Act).await;
    assert_eq!(state.key_id.as_deref(), Some(key.key_id().as_str()));
}

// ── a satellite's operator app ────────────────────────────────────────────────

struct View {
    pending: Vec<String>,
    accepted: Vec<String>,
}

impl View {
    fn lists_pending(&self, id: &str) -> bool {
        self.pending.iter().any(|d| d == id)
    }

    fn lists_accepted(&self, id: &str) -> bool {
        self.accepted.iter().any(|d| d == id)
    }
}

fn as_view(m: &ServerMsg) -> Option<View> {
    match m {
        ServerMsg::DeviceActAcceptances {
            pending, accepted, ..
        } => Some(View {
            pending: pending.iter().map(|e| e.device_id.clone()).collect(),
            accepted: accepted.iter().map(|e| e.device_id.clone()).collect(),
        }),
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

/// A connection to a satellite's socket that claims to be the Mac app (the
/// rig's fake verifier agrees), with the nonce its `Welcome` carried.
struct App {
    stream: UnixStream,
    nonce: String,
    inbox: Vec<ServerMsg>,
}

impl App {
    async fn connect(socket: &Path) -> App {
        let stream = UnixStream::connect(socket).await.expect("unix connect");
        let mut app = App {
            stream,
            nonce: String::new(),
            inbox: vec![],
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
        app.send(&ClientMsg::Subscribe {
            topics: vec![Topic::Devices, Topic::Decision],
            renders_decisions: false,
            renders_approvals: true,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .await;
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
            self.inbox.push(msg);
        }
    }

    /// `DeviceActAccept` with the connection's own nonce: the reply to it.
    async fn accept(&mut self, device_id: &str, key_id: &str, accept: bool) -> ServerMsg {
        let rid = request_id();
        self.send(&ClientMsg::DeviceActAccept {
            request_id: rid.clone(),
            device_id: device_id.to_string(),
            key_id: key_id.to_string(),
            accept,
            operator_nonce: Some(self.nonce.clone()),
        })
        .await;
        self.next_matching("the reply to DeviceActAccept", move |m| reply_to(m, &rid))
            .await
    }

    /// Ask for the view, and keep following it until one satisfies `pred`.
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

    /// Accept (or withdraw) `device_id` under `key`, and check the answer.
    async fn accept_and_check(&mut self, device_id: &str, key: &DeviceKey, accept: bool) {
        let id = device_id.to_string();
        self.wait_view("the device pending acceptance", |v| {
            v.lists_pending(&id) || v.lists_accepted(&id)
        })
        .await;
        let reply = self.accept(device_id, &key.key_id(), accept).await;
        let view = as_view(&reply).unwrap_or_else(|| panic!("{reply:?}"));
        assert_eq!(view.lists_accepted(device_id), accept, "{reply:?}");
    }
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

    /// Did the primary ever send this socket an `act` frame?
    fn was_sent_an_act(&self) -> bool {
        self.seen.iter().any(|f| f["uplink"] == "act")
    }
}

async fn raw_sat(primary: &Rig, name: &str, egress: Egress) -> RawSat {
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
    RawSat::connect(primary, &r.token, name, egress).await
}

// ── what a device is told ─────────────────────────────────────────────────────

/// One `DeviceActResult`: state, reason, who answered, what they chose.
type Outcome = (ActState, Option<ActRefusal>, Option<String>, Option<String>);

fn result_of(m: &ServerMsg, id: &str) -> Option<Outcome> {
    match m {
        ServerMsg::DeviceActResult {
            action_id,
            state,
            reason,
            by,
            choice,
            ..
        } if action_id == id => Some((*state, *reason, by.clone(), choice.clone())),
        _ => None,
    }
}

/// Is this the action's last word? Written out here, not asked of the daemon.
fn is_final(state: ActState) -> bool {
    matches!(
        state,
        ActState::Delivered
            | ActState::TakenBack
            | ActState::Stopped
            | ActState::NotRunning
            | ActState::Refused
            | ActState::Answered
            | ActState::AnsweredElsewhere
            | ActState::Lost
    )
}

fn refused(reason: ActRefusal) -> Outcome {
    (ActState::Refused, Some(reason), None, None)
}

fn received() -> Outcome {
    (ActState::Received, None, None, None)
}

fn answered(by: &str, choice: &str) -> Outcome {
    (
        ActState::Answered,
        None,
        Some(by.to_string()),
        Some(choice.to_string()),
    )
}

fn answered_elsewhere(by: &str, choice: Option<&str>) -> Outcome {
    (
        ActState::AnsweredElsewhere,
        None,
        Some(by.to_string()),
        choice.map(str::to_string),
    )
}

fn action_id_of(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceActSend { proof, .. }
        | ClientMsg::DeviceActStop { proof, .. }
        | ClientMsg::DeviceActAnswer { proof, .. } => proof.action_id.clone(),
        other => panic!("not an action: {other:?}"),
    }
}

impl<'k> Signer<'k> {
    /// An answer to option `option_index` (`label`) of block `block_index` of turn
    /// `turn_id` of `tag` on `host`, naming the held request `tool_use_id` when
    /// the question is one the session asked through `AskUserQuestion`.
    fn answer(
        &self,
        host: &str,
        tag: &str,
        tool_use_id: Option<&str>,
        turn_id: &str,
        block_index: u32,
        option_index: u32,
        label: &str,
        at_ms: u64,
    ) -> ClientMsg {
        let id = fresh_action_id();
        let body = format!(
            "{}\n{turn_id}\n{block_index}\n{option_index}\n{label}",
            tool_use_id.unwrap_or_default()
        );
        ClientMsg::DeviceActAnswer {
            host: host.into(),
            tag: tag.into(),
            tool_use_id: tool_use_id.map(str::to_string),
            turn_id: turn_id.into(),
            block_index,
            option_index,
            option_label: label.into(),
            proof: self.proof("answer", host, tag, body.as_bytes(), &id, at_ms),
        }
    }
}

impl Phone {
    /// Every result for `id` up to and including its last word.
    async fn story(&mut self, id: &str) -> Vec<Outcome> {
        let mut out: Vec<Outcome> = Vec::new();
        loop {
            let what = format!("a result for {id} (so far {out:?})");
            let m = self
                .conn
                .next_matching(&what, |m| result_of(m, id).is_some())
                .await;
            let outcome = result_of(&m, id).unwrap();
            out.push(outcome.clone());
            if is_final(outcome.0) {
                return out;
            }
        }
    }

    /// Every result for `id` up to and including the first that says `state`.
    async fn until(&mut self, id: &str, state: ActState) -> Vec<Outcome> {
        let mut out: Vec<Outcome> = Vec::new();
        loop {
            let what = format!("{state:?} for {id} (so far {out:?})");
            let m = self
                .conn
                .next_matching(&what, |m| result_of(m, id).is_some())
                .await;
            let outcome = result_of(&m, id).unwrap();
            out.push(outcome.clone());
            if outcome.0 == state {
                return out;
            }
        }
    }
}

/// Wait for a frame `pred` accepts, for at most `limit`.
async fn within(
    c: &mut Conn,
    limit: Duration,
    what: &str,
    pred: impl Fn(&ServerMsg) -> bool,
) -> ServerMsg {
    let found = tokio::time::timeout(limit, c.next_matching(what, pred)).await;
    match found {
        Ok(m) => m,
        Err(_) => panic!("no {what} within {limit:?}; unread: {:#?}", c.take_all()),
    }
}

/// The same wait on the operator app's socket.
async fn app_within(
    app: &mut App,
    limit: Duration,
    what: &str,
    pred: impl Fn(&ServerMsg) -> bool,
) -> ServerMsg {
    let found = tokio::time::timeout(limit, app.next_matching(what, pred)).await;
    match found {
        Ok(m) => m,
        Err(_) => panic!("no {what} within {limit:?}; unread: {:#?}", app.inbox),
    }
}

const TWO_SECONDS: Duration = Duration::from_secs(2);

// ── the operator app, as the Mac that decides ─────────────────────────────────

impl App {
    /// The next held request shown to this presenter.
    async fn next_request(&mut self) -> ApprovalRequestWire {
        match self
            .next_matching("an approval request", |m| {
                matches!(m, ServerMsg::ApprovalRequest { .. })
            })
            .await
        {
            ServerMsg::ApprovalRequest { request, .. } => request,
            _ => unreachable!(),
        }
    }

    /// The Mac's decision on a held request, with the connection's nonce.
    async fn decide(&mut self, request_id: &str, decision: ApprovalDecision) {
        self.send(&ClientMsg::ApprovalAnswer {
            request_id: request_id.into(),
            decision,
            window_id: "win-1".into(),
            operator_nonce: Some(self.nonce.clone()),
        })
        .await;
    }

    async fn deny(&mut self, request_id: &str) {
        self.decide(request_id, plain(DecisionKind::Deny)).await;
    }

    async fn allow_once(&mut self, request_id: &str) {
        self.decide(request_id, plain(DecisionKind::AllowOnce))
            .await;
    }

    /// The Mac answers the one single-select question with `label`.
    async fn answer_db(&mut self, request_id: &str, label: &str) {
        self.decide(
            request_id,
            ApprovalDecision {
                kind: DecisionKind::AnswerQuestions,
                note: None,
                answers: Some(vec![QuestionAnswer {
                    question: Q_DB.into(),
                    selected: vec![label.into()],
                    other: None,
                }]),
                candidate_id: None,
                rule_text: None,
                scope: None,
            },
        )
        .await;
    }

    /// The Mac's per-focus switch.
    async fn set_gate(&mut self, tag: &str, open: bool) -> ServerMsg {
        let nonce = self.nonce.clone();
        self.set_gate_with(tag, open, Some(nonce)).await
    }

    async fn set_gate_with(&mut self, tag: &str, open: bool, nonce: Option<String>) -> ServerMsg {
        // Every switch (and every acceptance) re-sends the list as it stood
        // before the change, to a connection that starts following it. One left
        // unread from an earlier call already "shows" the state asked for here,
        // and matching it would return before this switch took effect.
        self.inbox
            .retain(|m| !matches!(m, ServerMsg::FocusDeviceGates { .. }));
        let rid = request_id();
        self.send(&ClientMsg::FocusDeviceSendSet {
            request_id: rid.clone(),
            tag: tag.into(),
            open,
            operator_nonce: nonce,
        })
        .await;
        // The app is also sent the current list as it starts following, so the
        // answer is the first list that shows the change asked for.
        let tag = tag.to_string();
        self.next_matching("the answer to the switch", move |m| {
            matches!(m, ServerMsg::FocusDeviceGates { closed } if closed.contains(&tag) != open)
                || matches!(m, ServerMsg::DeviceAdminError { request_id: r, .. } if *r == rid)
        })
        .await
    }
}

fn plain(kind: DecisionKind) -> ApprovalDecision {
    ApprovalDecision {
        kind,
        note: None,
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

// ── the fake CLI's side ───────────────────────────────────────────────────────

/// Every permission answer the fake CLI was written, as its body
/// (`{"behavior": ...}`), in order.
fn cli_answers(fake_dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(fake_dir.join("responses.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let line: Value = serde_json::from_str(l).unwrap();
            line["response"]["response"]["response"].clone()
        })
        .collect()
}

/// Does anything the daemon wrote to the CLI's stdin allow a tool?
fn stdin_allows(fake_dir: &Path) -> bool {
    std::fs::read_to_string(fake_dir.join("stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .any(|f| {
            f["type"] == "control_response" && f["response"]["response"]["behavior"] == "allow"
        })
}

/// Say `text` to `tag`'s session, as the Mac's user.
fn say(sat: &Sat, tag: &str, text: &str) {
    sat.session_mgr
        .lock()
        .unwrap()
        .send_user_message(tag, text, &[])
        .expect("the message is accepted");
}

/// What a phone attached to `tag` is told about its questions and stalls.
fn question_state(m: &ServerMsg) -> Option<(Option<String>, String, u32, QuestionState)> {
    match m {
        ServerMsg::SessionQuestionState {
            tool_use_id,
            turn_id,
            block_index,
            state,
            ..
        } => Some((
            tool_use_id.clone(),
            turn_id.clone(),
            *block_index,
            state.clone(),
        )),
        _ => None,
    }
}

fn stall(m: &ServerMsg) -> Option<(String, String, String, StallState)> {
    match m {
        ServerMsg::SessionApprovalStall {
            stall_id,
            tool,
            target,
            state,
            ..
        } => Some((stall_id.clone(), tool.clone(), target.clone(), *state)),
        _ => None,
    }
}

fn gate_open(m: &ServerMsg) -> Option<bool> {
    match m {
        ServerMsg::SessionDeviceGate { open, .. } => Some(*open),
        _ => None,
    }
}

/// `base64url(SHA-256(request_id))`, first 16 characters, written out here.
fn expected_stall_id(request_id: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(request_id.as_bytes()))[..16].to_string()
}

// ── the world ─────────────────────────────────────────────────────────────────

/// A real primary, a paired phone on Act accepted on the satellite `sat`, that
/// satellite's operator app (a presenter of held requests), a fake CLI under
/// `cody-1`, and the bookkeeping to move every daemon's Act clock together.
struct World {
    // Declared first, so the sessions end while the rig's environment lock is held.
    _sessions: SatelliteSessions,
    phone: Phone,
    key: DeviceKey,
    app: App,
    admin: Conn,
    sat: Sat,
    primary: Rig,
    fake: PathBuf,
    /// Everything the phone's attach was sent, as JSON, for the "never anywhere" checks.
    phone_log: Vec<String>,
    ahead: Duration,
}

impl World {
    async fn new() -> World {
        let primary = Rig::with_sessions().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join(&primary, HOST, Egress::Personal, true).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        app.accept_and_check(&phone.id, &key, true).await;
        phone
            .state("the host accepting", |s| s.hosts == [HOST])
            .await;
        let guard = SatelliteSessions(Arc::clone(&sat.session_mgr));
        let fake = spawn_fake_session(&sat, TAG);
        open_registry(&sat, &[(TAG, "/code/blog")]);
        World {
            _sessions: guard,
            phone,
            key,
            app,
            admin,
            sat,
            primary,
            fake,
            phone_log: Vec::new(),
            ahead: Duration::ZERO,
        }
    }

    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    /// Move the Act clock of the primary and of the satellite forward.
    fn advance(&mut self, by: Duration) {
        self.primary.server.advance_act_clock(by);
        self.sat.server.advance_act_clock(by);
        self.ahead += by;
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    fn send_msg(&self, text: &str) -> ClientMsg {
        self.signer().send(HOST, TAG, text, self.now_ms())
    }

    /// An answer naming the held request `tool_use_id` (or none), signed now.
    fn answer_msg(
        &self,
        tool_use_id: Option<&str>,
        turn_id: &str,
        block_index: u32,
        option_index: u32,
        label: &str,
    ) -> ClientMsg {
        self.signer().answer(
            HOST,
            TAG,
            tool_use_id,
            turn_id,
            block_index,
            option_index,
            label,
            self.now_ms(),
        )
    }

    /// Send `msg` as the phone and read what it is told, to the last word.
    async fn run(&mut self, msg: &ClientMsg) -> Vec<Outcome> {
        let id = action_id_of(msg);
        self.phone.conn.send(msg).await;
        self.phone.story(&id).await
    }

    /// Send `msg` as the phone and read what it is told up to the first `state`.
    async fn run_until(&mut self, msg: &ClientMsg, state: ActState) -> Vec<Outcome> {
        let id = action_id_of(msg);
        self.phone.conn.send(msg).await;
        self.phone.until(&id, state).await
    }

    /// The phone attaches to `tag` on the satellite through the primary, as a
    /// phone does: list the host's focuses, attach, read the snapshot.
    async fn attach_phone(&mut self) {
        self.phone
            .conn
            .send(&ClientMsg::FocusList {
                host: Some(HOST.into()),
            })
            .await;
        self.phone
            .conn
            .next_matching("the focus list", |m| {
                matches!(m, ServerMsg::FocusListResp { .. })
            })
            .await;
        self.phone
            .conn
            .send(&ClientMsg::SessionAttach {
                tag: TAG.into(),
                host: Some(HOST.into()),
                approval_cards: false,
            })
            .await;
        self.phone
            .conn
            .next_matching("the transcript snapshot", |m| {
                matches!(m, ServerMsg::SessionTurns { .. })
            })
            .await;
    }

    /// The next frame on the phone's attach that `pred` accepts, remembered.
    async fn phone_sees(
        &mut self,
        limit: Duration,
        what: &str,
        pred: impl Fn(&ServerMsg) -> bool,
    ) -> ServerMsg {
        let m = within(&mut self.phone.conn, limit, what, pred).await;
        self.phone_log.push(serde_json::to_string(&m).unwrap());
        m
    }

    /// Everything the phone has been sent that is still unread, remembered; the
    /// whole record as one string.
    async fn phone_record(&mut self) -> String {
        self.phone.conn.sync().await;
        for m in self.phone.conn.take_all() {
            self.phone_log.push(serde_json::to_string(&m).unwrap());
        }
        self.phone_log.join("\n")
    }

    /// A local client on the satellite, attached to `tag`'s transcript.
    async fn local(&self) -> Conn {
        let mut c = Rig::unix_at(&self.sat.socket, vec![]).await;
        c.send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: None,
            approval_cards: false,
        })
        .await;
        c.next_matching("the transcript snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
        c
    }

    /// The turns of the focus as a client attaching now is shown them.
    async fn snapshot(&self) -> Vec<Turn> {
        let mut c = Rig::unix_at(&self.sat.socket, vec![]).await;
        c.send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: None,
            approval_cards: false,
        })
        .await;
        match c
            .next_matching("the transcript snapshot", |m| {
                matches!(m, ServerMsg::SessionTurns { .. })
            })
            .await
        {
            ServerMsg::SessionTurns { turns, .. } => turns,
            _ => unreachable!(),
        }
    }

    /// Hold the fixture `name`'s request(s): the CLI asks, the Mac is shown it.
    async fn ask(&mut self, fixture: &str) -> ApprovalRequestWire {
        say(&self.sat, TAG, &format!("please FIXTURE:{fixture}"));
        self.app.next_request().await
    }

    /// Is a request with `tool_use_id` still held for the Mac?
    fn is_held(&self, tool_use_id: &str) -> bool {
        self.sat
            .broker
            .held_for_tag(TAG)
            .iter()
            .any(|w| w.tool_use_id == tool_use_id)
    }

    /// The phone's attach shows a question: its first state frame.
    async fn open_question(&mut self) -> (Option<String>, String, u32, QuestionState) {
        let m = self
            .phone_sees(Duration::from_secs(5), "a question state", |m| {
                question_state(m).is_some()
            })
            .await;
        question_state(&m).unwrap()
    }
}

/// Hold a `CONFIRM:` card turn: a file the fake CLI replays as an assistant line.
fn card_transcript(dir: &Path, name: &str, question: &str, labels: &[&str]) -> PathBuf {
    let opts: Vec<Value> = labels.iter().map(|l| json!({"l": l, "d": ""})).collect();
    let confirm = format!(
        "CONFIRM:{}",
        json!({"q": question, "h": "Choice", "opts": opts})
    );
    let line = json!({
        "type": "assistant",
        "message": {
            "id": format!("msg_{name}"), "type": "message", "role": "assistant",
            "model": "claude-haiku-4-5",
            "content": [{"type": "text", "text": confirm}],
            "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 1, "output_tokens": 1}, "context_management": null
        },
        "parent_tool_use_id": null,
        "session_id": "s-card",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": "2026-12-01T12:00:00.000Z"
    });
    let path = dir.join(format!("{name}.jsonl"));
    std::fs::write(&path, format!("{line}\n")).unwrap();
    path
}

// ═════════════════════════════════════════════════════════════════════════════
// answering a held question
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_device_answers_a_held_question_and_the_session_continues() {
    let mut w = World::new().await;
    w.attach_phone().await;
    let wire = w.ask("act_ask_single").await;
    assert_eq!(wire.tool_use_id, "toolu_act_ask_single");
    // The phone is shown the question, open and answerable.
    let (tool_use_id, turn_id, block, state) = w.open_question().await;
    assert_eq!(tool_use_id.as_deref(), Some("toolu_act_ask_single"));
    assert_eq!(state, QuestionState::Open { answerable: true });

    // Option 2 (index 1): SQLite.
    let msg = w.answer_msg(Some("toolu_act_ask_single"), &turn_id, block, 1, "SQLite");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered(PHONE, "SQLite")],
        "told it took, by the device that answered and with what it chose"
    );

    // The CLI was written exactly one allow, carrying the chosen label.
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["behavior"], "allow");
    assert_eq!(answers[0]["updatedInput"]["answers"][Q_DB], "SQLite");

    // The Mac is told who answered: the device, not a window.
    let resolved = app_within(&mut w.app, TWO_SECONDS, "approval_resolved", |m| {
        matches!(m, ServerMsg::ApprovalResolved { .. })
    })
    .await;
    let ServerMsg::ApprovalResolved {
        request_id,
        outcome,
        by_window,
        by_device,
        ..
    } = resolved
    else {
        unreachable!()
    };
    assert_eq!(request_id, wire.request_id);
    assert_eq!(outcome, "answered");
    assert_eq!(by_device.as_deref(), Some(PHONE));
    assert_eq!(by_window, None);

    // The phone's attach shows it answered, by whom and what.
    let m = w
        .phone_sees(TWO_SECONDS, "the question answered", |m| {
            matches!(
                question_state(m),
                Some((_, _, _, QuestionState::Answered { .. }))
            )
        })
        .await;
    let (_, _, _, state) = question_state(&m).unwrap();
    assert_eq!(
        state,
        QuestionState::Answered {
            by: PHONE.into(),
            choice: Some("SQLite".into())
        }
    );
    // And the session went on: the fake CLI finished the turn.
    w.phone_sees(Duration::from_secs(5), "the turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;
    assert!(!w.is_held("toolu_act_ask_single"));
}

/// Both orders of the race between the Mac and a device.
async fn the_race(mac_first: bool) {
    let mut w = World::new().await;
    w.attach_phone().await;
    let wire = w.ask("act_ask_single").await;
    let (_, turn_id, block, _) = w.open_question().await;
    let device = w.answer_msg(Some("toolu_act_ask_single"), &turn_id, block, 1, "SQLite");

    if mac_first {
        w.app.answer_db(&wire.request_id, "Postgres").await;
        Rig::wait_until("the CLI to be answered by the Mac", || {
            cli_answers(&w.fake).len() == 1
        })
        .await;
        let told = w.run(&device).await;
        assert_eq!(
            told.last().unwrap(),
            &answered_elsewhere(HOST, Some("Postgres")),
            "the device is told the Mac answered, and what: {told:?}"
        );
        assert_eq!(
            cli_answers(&w.fake)[0]["updatedInput"]["answers"][Q_DB],
            "Postgres"
        );
    } else {
        assert_eq!(
            w.run(&device).await,
            vec![received(), answered(PHONE, "SQLite")]
        );
        Rig::wait_until("the CLI to be answered by the device", || {
            cli_answers(&w.fake).len() == 1
        })
        .await;
        w.app.answer_db(&wire.request_id, "Postgres").await;
        let refusal = app_within(
            &mut w.app,
            TWO_SECONDS,
            "the Mac's late answer refused",
            |m| matches!(m, ServerMsg::ApprovalAnswerRefused { .. }),
        )
        .await;
        let ServerMsg::ApprovalAnswerRefused {
            request_id,
            code,
            outcome,
            ..
        } = refusal
        else {
            unreachable!()
        };
        assert_eq!(request_id, wire.request_id);
        assert_eq!(code, AnswerRefusal::AlreadyResolved);
        assert_eq!(outcome.as_deref(), Some("answered"));
        assert_eq!(
            cli_answers(&w.fake)[0]["updatedInput"]["answers"][Q_DB],
            "SQLite"
        );
    }
    // Either way the CLI heard exactly one answer.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cli_answers(&w.fake).len(), 1, "first answer wins");
}

#[tokio::test]
async fn first_answer_wins_between_mac_and_device() {
    the_race(true).await;
    the_race(false).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// a card: the option's label, sent as the device's message
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_card_question_is_answered_as_a_labelled_device_message() {
    let mut w = World::new().await;
    w.attach_phone().await;
    let card = card_transcript(
        w.sat.tmp.path(),
        "card-1",
        "Which database should we use?",
        &["Postgres", "SQLite"],
    );
    say(
        &w.sat,
        TAG,
        &format!("pick one TRANSCRIPT:{}", card.display()),
    );
    // The phone is shown the card as an open question with no tool call behind it.
    let (tool_use_id, turn_id, block, state) = w.open_question().await;
    assert_eq!(tool_use_id, None, "a CONFIRM card has no tool call");
    assert_eq!(state, QuestionState::Open { answerable: true });
    // Let the card's turn end, so the session is idle.
    w.phone_sees(Duration::from_secs(5), "the card turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;

    // The device answers option 2: its label goes in as the device's message.
    let msg = w.answer_msg(None, &turn_id, block, 1, "SQLite");
    let told = w.run(&msg).await;
    assert_eq!(told.first(), Some(&received()), "{told:?}");
    let (state, reason, _by, choice) = told.last().unwrap().clone();
    assert_eq!((state, reason), (ActState::Answered, None), "{told:?}");
    assert_eq!(choice.as_deref(), Some("SQLite"));
    Rig::wait_until("the CLI to read the label", || {
        user_texts(&w.fake).iter().any(|t| t == "SQLite")
    })
    .await;
    // The agent was told which device answered, in the note in front of it.
    assert!(
        raw_user_texts(&w.fake).contains(&"<nostromo-note>Sent from iPhone \"Rivera iPhone\" (a paired device). It has a small screen and no Mac-only controls.</nostromo-note>\n\nSQLite".to_string()),
        "{:?}",
        raw_user_texts(&w.fake)
    );
    // The turn it started is labelled with the phone.
    let turns = w.snapshot().await;
    let labelled = turns
        .iter()
        .find(|t| t.user_input == "SQLite")
        .expect("the label started a turn");
    assert_eq!(
        labelled.sent_from,
        Some(SentFrom {
            device_name: PHONE.into(),
            device_kind: DeviceKind::Iphone,
        })
    );
    // The phone's attach now shows the card answered, by it, with the label.
    let m = w
        .phone_sees(TWO_SECONDS, "the card answered", |m| {
            matches!(
                question_state(m),
                Some((_, _, _, QuestionState::Answered { .. }))
            )
        })
        .await;
    assert_eq!(
        question_state(&m).unwrap().3,
        QuestionState::Answered {
            by: PHONE.into(),
            choice: Some("SQLite".into())
        }
    );

    // A second answer, after that later user turn, is answered elsewhere and
    // nothing more reaches the session.
    w.advance(Duration::from_secs(3));
    let sent_before = user_texts(&w.fake).len();
    let again = w.answer_msg(None, &turn_id, block, 0, "Postgres");
    assert_eq!(
        w.run(&again).await.last().unwrap(),
        &answered_elsewhere(PHONE, Some("SQLite")),
        "the first answer stands, and the late one is told what it was"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(user_texts(&w.fake).len(), sent_before, "nothing was sent");
}

#[tokio::test]
async fn a_card_answered_on_the_mac_is_answered_elsewhere_by_this_host() {
    let mut w = World::new().await;
    w.attach_phone().await;
    let card = card_transcript(
        w.sat.tmp.path(),
        "card-2",
        "Which database should we use?",
        &["Postgres", "SQLite"],
    );
    say(
        &w.sat,
        TAG,
        &format!("pick one TRANSCRIPT:{}", card.display()),
    );
    let (_, turn_id, block, _) = w.open_question().await;
    w.phone_sees(Duration::from_secs(5), "the card turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;
    // Typed on the Mac, exactly one of the labels.
    say(&w.sat, TAG, "Postgres");
    let start = Instant::now();
    while !w
        .snapshot()
        .await
        .iter()
        .any(|t| t.user_input == "Postgres")
    {
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the typed turn never appeared"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let msg = w.answer_msg(None, &turn_id, block, 1, "SQLite");

    assert_eq!(
        w.run(&msg).await.last().unwrap(),
        &answered_elsewhere(HOST, Some("Postgres")),
        "by this Mac, and what it chose"
    );
    assert!(
        !user_texts(&w.fake).iter().any(|t| t == "SQLite"),
        "the device's label was never sent"
    );
}

#[tokio::test]
async fn a_card_answered_in_free_text_on_the_mac_reports_no_choice_to_the_late_device() {
    let mut w = World::new().await;
    w.attach_phone().await;
    let card = card_transcript(
        w.sat.tmp.path(),
        "card-3",
        "Which database should we use?",
        &["Postgres", "SQLite"],
    );
    say(
        &w.sat,
        TAG,
        &format!("pick one TRANSCRIPT:{}", card.display()),
    );
    let (_, turn_id, block, _) = w.open_question().await;
    w.phone_sees(Duration::from_secs(5), "the card turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;
    // Typed on the Mac: not any option's label.
    say(&w.sat, TAG, "whichever is fastest");
    let start = Instant::now();
    while !w
        .snapshot()
        .await
        .iter()
        .any(|t| t.user_input == "whichever is fastest")
    {
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the typed turn never appeared"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let msg = w.answer_msg(None, &turn_id, block, 1, "SQLite");

    assert_eq!(
        w.run(&msg).await.last().unwrap(),
        &answered_elsewhere(HOST, None),
        "free text is not a choice; the device's own label must not be reported as what was chosen"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// what a device may not answer
// ═════════════════════════════════════════════════════════════════════════════

/// A transcript of one finished turn: the assistant asked `AskUserQuestion`
/// (a tool call, id `tool_use_id`) and the call's result is already in.
fn answered_question_transcript(dir: &Path, name: &str, tool_use_id: &str) -> PathBuf {
    let ask = json!({
        "type": "assistant",
        "message": {
            "id": format!("msg_{name}"), "type": "message", "role": "assistant",
            "model": "claude-haiku-4-5",
            "content": [{
                "type": "tool_use", "id": tool_use_id, "name": "AskUserQuestion",
                "input": {"questions": [{
                    "question": Q_DB, "header": "Database", "multiSelect": false,
                    "options": [
                        {"label": "Postgres", "description": "about Postgres"},
                        {"label": "SQLite", "description": "about SQLite"}
                    ]
                }]}
            }],
            "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 1, "output_tokens": 1}, "context_management": null
        },
        "parent_tool_use_id": null,
        "session_id": "s-card",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": "2026-12-01T12:00:00.000Z"
    });
    let result = json!({
        "type": "user",
        "message": {"role": "user", "content": [{
            "type": "tool_result", "tool_use_id": tool_use_id,
            "content": "User has answered your questions: Postgres", "is_error": false
        }]},
        "session_id": "s-card",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": "2026-12-01T12:00:01.000Z"
    });
    let path = dir.join(format!("{name}.jsonl"));
    std::fs::write(&path, format!("{ask}\n{result}\n")).unwrap();
    path
}

#[tokio::test]
async fn an_old_question_whose_result_is_in_is_answered_elsewhere_and_never_sent_again_as_a_message(
) {
    let mut w = World::new().await;
    w.attach_phone().await;
    let path = answered_question_transcript(w.sat.tmp.path(), "old-card", "toolu_old_card");
    say(
        &w.sat,
        TAG,
        &format!("an old question TRANSCRIPT:{}", path.display()),
    );
    w.phone_sees(Duration::from_secs(5), "the turn to complete", |m| {
        matches!(
            m,
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnCompleted { .. },
                ..
            }
        )
    })
    .await;
    // Nothing is held, no later user turn exists: only the result says it was answered.
    assert!(!w.is_held("toolu_old_card"));
    let (turn_id, block) = w
        .snapshot()
        .await
        .iter()
        .find_map(|t| {
            t.blocks
                .iter()
                .position(|b| matches!(b, TurnBlock::AskQuestion { .. }))
                .map(|i| (t.id.clone(), i as u32))
        })
        .expect("the card is in the transcript");
    let sent_before = user_texts(&w.fake).len();

    // Whether the device names the card's tool call or not.
    for (n, tool_use_id) in [Some("toolu_old_card"), None].into_iter().enumerate() {
        w.advance(Duration::from_secs(3));
        let msg = w.answer_msg(tool_use_id, &turn_id, block, 1, "SQLite");
        let told = w.run(&msg).await;
        assert_eq!(
            told.last().unwrap(),
            &answered_elsewhere(HOST, None),
            "{n}: answered on the Mac, so no choice to report: {told:?}"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        user_texts(&w.fake).len(),
        sent_before,
        "the label was never sent to the session"
    );
}

#[tokio::test]
async fn multi_question_and_multi_select_are_not_device_answerable() {
    for (fixture, tool_use_id) in [
        ("ask_user_question", "toolu_ask_user_question_0"),
        ("act_ask_multi_select", "toolu_act_ask_multi"),
    ] {
        let mut w = World::new().await;
        w.attach_phone().await;
        let wire = w.ask(fixture).await;
        assert_eq!(wire.tool_use_id, tool_use_id);
        let m = w
            .phone_sees(Duration::from_secs(5), "the question not answerable", |m| {
                question_state(m).is_some_and(|q| q.3 == QuestionState::Open { answerable: false })
            })
            .await;
        let (_, turn_id, block, state) = question_state(&m).unwrap();
        assert_eq!(
            state,
            QuestionState::Open { answerable: false },
            "{fixture}: the phone is told to answer it on the Mac"
        );

        // A crafted answer to it anyway is refused, and the request stays held.
        let msg = w.answer_msg(Some(tool_use_id), &turn_id, block, 0, "Postgres");
        let told = w.run(&msg).await;
        assert_eq!(
            told.last().unwrap(),
            &refused(ActRefusal::NotAnswerable),
            "{fixture}: {told:?}"
        );
        assert!(w.is_held(tool_use_id), "{fixture}: still held");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            cli_answers(&w.fake).is_empty(),
            "{fixture}: the CLI heard nothing"
        );

        // The Mac's own answer still applies.
        if fixture == "act_ask_multi_select" {
            w.app
                .decide(
                    &wire.request_id,
                    ApprovalDecision {
                        kind: DecisionKind::AnswerQuestions,
                        note: None,
                        answers: Some(vec![QuestionAnswer {
                            question: "Which databases should we support?".into(),
                            selected: vec!["SQLite".into(), "Postgres".into()],
                            other: None,
                        }]),
                        candidate_id: None,
                        rule_text: None,
                        scope: None,
                    },
                )
                .await;
            Rig::wait_until("the Mac's answer to reach the CLI", || {
                cli_answers(&w.fake).len() == 1
            })
            .await;
            assert_eq!(cli_answers(&w.fake)[0]["behavior"], "allow");
        }
    }
}

#[tokio::test]
async fn no_device_message_can_answer_a_tool_permission_prompt() {
    let mut w = World::new().await;
    w.attach_phone().await;
    let wire = w.ask("act_bash_force_push").await;
    assert_eq!(wire.tool_use_id, "toolu_act_force_push");
    let m = w
        .phone_sees(Duration::from_secs(5), "the stall", |m| stall(m).is_some())
        .await;
    assert_eq!(stall(&m).unwrap().1, "Bash");
    // The phone has no turn with a question to point at: any turn id will do.
    let turn_id = w.snapshot().await.last().expect("a turn").id.clone();

    // (a) A `device_act_answer` carrying the Bash request's tool-use id, with
    // any label, is refused: the broker's questions-only path says no.
    for (n, label) in ["Allow once", "allow", "Yes", "1"].into_iter().enumerate() {
        w.advance(Duration::from_secs(3));
        let msg = w.answer_msg(Some("toolu_act_force_push"), &turn_id, 0, n as u32, label);
        assert_eq!(
            w.run(&msg).await.last().unwrap(),
            &refused(ActRefusal::NotAnswerable),
            "an answer labelled {label:?}"
        );
        assert!(w.is_held("toolu_act_force_push"), "{label:?}: still held");
    }
    // (d) ... and an invented label on a card that does not exist.
    w.advance(Duration::from_secs(3));
    let invented = w.answer_msg(None, &turn_id, 0, 0, "Allow once");
    let told = w.run(&invented).await;
    assert!(
        matches!(told.last().unwrap().0, ActState::Refused),
        "{told:?}"
    );

    // (b) The Mac's verbs, over the phone's own (network) socket: all refused.
    let nonce_free = |request_id: &str| ClientMsg::ApprovalAnswer {
        request_id: request_id.into(),
        decision: plain(DecisionKind::AllowOnce),
        window_id: "win-phone".into(),
        operator_nonce: None,
    };
    for crafted in [
        nonce_free(&wire.request_id),
        ClientMsg::SessionAnswerPermission {
            tag: TAG.into(),
            request_id: wire.request_id.clone(),
            decision: PermissionDecision::Allow,
        },
        ClientMsg::DecisionAnswer {
            request_id: wire.request_id.clone(),
            choice_id: Some("allow".into()),
            operator_nonce: None,
        },
    ] {
        w.phone.conn.send(&crafted).await;
        let err = within(
            &mut w.phone.conn,
            Duration::from_secs(5),
            "a refusal",
            |m| matches!(m, ServerMsg::Error { .. }),
        )
        .await;
        let ServerMsg::Error { message } = err else {
            unreachable!()
        };
        assert!(
            message.starts_with("requires_secure_connection"),
            "{crafted:?} -> {message}"
        );
    }

    // (c) Plain device messages that merely say yes, and one dressed as an
    // approval body, are queued as messages and never an answer.
    let dressed = json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": "cli-1", "response": {"behavior": "allow"}}
    })
    .to_string();
    for text in ["allow", "yes", "1", dressed.as_str()] {
        w.advance(Duration::from_secs(3));
        let msg = w.send_msg(text);
        let told = w.run_until(&msg, ActState::Queued).await;
        assert_eq!(
            told,
            vec![received(), (ActState::Queued, None, None, None)],
            "{text:?} is a message queued behind the held turn"
        );
        assert!(w.is_held("toolu_act_force_push"), "{text:?}: still held");
    }

    // After all of that the request is still held, the CLI heard nothing, and
    // the Mac's own answer still applies.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(w.is_held("toolu_act_force_push"));
    assert!(
        cli_answers(&w.fake).is_empty(),
        "{:?}",
        cli_answers(&w.fake)
    );
    assert!(!stdin_allows(&w.fake));
    w.app.allow_once(&wire.request_id).await;
    Rig::wait_until("the Mac's answer to reach the CLI", || {
        cli_answers(&w.fake).len() == 1
    })
    .await;
    assert_eq!(
        cli_answers(&w.fake)[0]["behavior"],
        "allow",
        "the Mac's allow"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// the stall card
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_stall_shows_waiting_then_the_outcome_within_2s() {
    let mut w = World::new().await;
    w.attach_phone().await;

    // A force push waits on the Mac.
    let wire = w.ask("act_bash_force_push").await;
    let m = w
        .phone_sees(Duration::from_secs(5), "a waiting stall", |m| {
            stall(m).is_some_and(|s| s.3 == StallState::Waiting)
        })
        .await;
    let (id, tool, target, state) = stall(&m).unwrap();
    assert_eq!((tool.as_str(), target.as_str()), ("Bash", "git"));
    assert_eq!(state, StallState::Waiting);
    assert_eq!(id, expected_stall_id(&wire.request_id));
    // A message sent meanwhile is queued behind the held turn.
    let msg = w.send_msg("while you wait, summarise the diff");
    assert_eq!(
        w.run_until(&msg, ActState::Queued).await,
        vec![received(), (ActState::Queued, None, None, None)]
    );

    // The Mac denies it: the phone is told within 2 s, under the same stall id.
    w.app.deny(&wire.request_id).await;
    let m = w
        .phone_sees(TWO_SECONDS, "the stall denied", |m| {
            stall(m).is_some_and(|s| s.3 == StallState::Denied)
        })
        .await;
    assert_eq!(stall(&m).unwrap().0, id);

    // A second request is approved.
    let second = w.ask("act_bash_status").await;
    let m = w
        .phone_sees(Duration::from_secs(5), "a second waiting stall", |m| {
            stall(m).is_some_and(|s| s.3 == StallState::Waiting && s.2 == "git" && s.0 != id)
        })
        .await;
    assert_eq!(stall(&m).unwrap().0, expected_stall_id(&second.request_id));
    w.app.allow_once(&second.request_id).await;
    let m = w
        .phone_sees(TWO_SECONDS, "the stall approved", |m| {
            stall(m).is_some_and(|s| s.3 == StallState::Approved)
        })
        .await;
    assert_eq!(stall(&m).unwrap().0, expected_stall_id(&second.request_id));

    // Neither request id was ever sent.
    let record = w.phone_record().await;
    assert!(!record.contains(&wire.request_id), "{record}");
    assert!(!record.contains(&second.request_id), "{record}");
}

#[tokio::test]
async fn a_planted_secret_in_a_command_never_reaches_the_phone() {
    let mut w = World::new().await;
    w.attach_phone().await;

    // One request carries a leading `NAME=secret`, the other the secret as a
    // later argument; both wait on the Mac at once.
    say(&w.sat, TAG, "please FIXTURE:act_bash_planted_secrets");
    let first = w.app.next_request().await;
    let second = w.app.next_request().await;
    let ids = [first.request_id.clone(), second.request_id.clone()];
    for want in ids.iter().map(|r| expected_stall_id(r)) {
        w.phone_sees(Duration::from_secs(5), "a waiting stall", |m| {
            stall(m).is_some_and(|s| s.0 == want && s.3 == StallState::Waiting)
        })
        .await;
    }
    // Both end, so the outcome frames are sent too.
    w.app.deny(&first.request_id).await;
    w.app.allow_once(&second.request_id).await;
    for want in ids.iter().map(|r| expected_stall_id(r)) {
        w.phone_sees(TWO_SECONDS, "an ended stall", |m| {
            stall(m).is_some_and(|s| s.0 == want && s.3 != StallState::Waiting)
        })
        .await;
    }

    let record = w.phone_record().await;
    for secret in [SECRET_A, SECRET_B] {
        assert!(
            !record.contains(secret),
            "{secret} reached the phone: {record}"
        );
    }
    // What the phone was told is the tool and the first command word only.
    let words: Vec<String> = record
        .lines()
        .filter_map(|l| serde_json::from_str::<ServerMsg>(l).ok())
        .filter_map(|m| stall(&m).map(|s| s.2))
        .collect();
    assert!(words.iter().all(|t| t == "git" || t == "curl"), "{words:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// the per-focus switch
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_mac_switches_device_messages_off_within_2s() {
    let mut w = World::new().await;
    w.attach_phone().await;
    // The phone is told the focus takes device messages.
    let m = w
        .phone_sees(Duration::from_secs(5), "the gate", |m| {
            gate_open(m).is_some()
        })
        .await;
    assert_eq!(gate_open(&m), Some(true));
    let first = w.send_msg("hello before the switch");
    assert_eq!(
        w.run(&first).await.last().unwrap().0,
        ActState::Delivered,
        "an idle session takes it"
    );

    // Not the operator app: refused, and nothing changes.
    let mut other = Rig::unix_at(&w.sat.socket, vec![]).await;
    other
        .send(&ClientMsg::FocusDeviceSendSet {
            request_id: "r-other".into(),
            tag: TAG.into(),
            open: false,
            operator_nonce: None,
        })
        .await;
    let refusal = other
        .next_matching("the refusal", |m| {
            matches!(m, ServerMsg::DeviceAdminError { .. })
        })
        .await;
    let ServerMsg::DeviceAdminError { request_id, reason } = refusal else {
        unreachable!()
    };
    assert_eq!(
        (request_id.as_str(), reason.as_str()),
        ("r-other", "not_permitted")
    );
    // The operator app with a wrong nonce: refused too.
    let wrong = w
        .app
        .set_gate_with(TAG, false, Some("not-my-nonce".into()))
        .await;
    assert!(
        matches!(&wrong, ServerMsg::DeviceAdminError { reason, .. } if reason == "not_permitted"),
        "{wrong:?}"
    );
    // A paired phone's own socket may not send it either.
    w.phone
        .conn
        .send(&ClientMsg::FocusDeviceSendSet {
            request_id: "r-phone".into(),
            tag: TAG.into(),
            open: false,
            operator_nonce: None,
        })
        .await;
    within(&mut w.phone.conn, Duration::from_secs(5), "the phone's refusal", |m| {
        matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
    })
    .await;
    w.advance(Duration::from_secs(3));
    let still_open = w.send_msg("still open");
    assert_eq!(
        w.run(&still_open).await.last().unwrap().0,
        ActState::Delivered
    );

    // The operator app, with its nonce: switched off.
    let reply = w.app.set_gate(TAG, false).await;
    let ServerMsg::FocusDeviceGates { closed } = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(closed, [TAG]);
    // The attach sees it within 2 s.
    let m = w
        .phone_sees(TWO_SECONDS, "the gate closing", |m| {
            gate_open(m) == Some(false)
        })
        .await;
    assert_eq!(gate_open(&m), Some(false));
    // A device action after that is refused, and nothing reaches the session.
    w.advance(Duration::from_secs(3));
    let texts_before = user_texts(&w.fake).len();
    let after = w.send_msg("after the switch");
    assert_eq!(
        w.run(&after).await.last().unwrap(),
        &refused(ActRefusal::FocusClosed)
    );
    // An answer spends the same message allowance as a send, so it waits its turn.
    w.advance(Duration::from_secs(3));
    let answer = w.answer_msg(None, "t0", 0, 0, "Postgres");
    assert_eq!(
        w.run(&answer).await.last().unwrap(),
        &refused(ActRefusal::FocusClosed),
        "an answer is a device action too"
    );
    assert_eq!(user_texts(&w.fake).len(), texts_before);

    // Switched back on: the phone is told, and the next message goes in.
    w.app.set_gate(TAG, true).await;
    let m = w
        .phone_sees(TWO_SECONDS, "the gate reopening", |m| {
            gate_open(m) == Some(true)
        })
        .await;
    assert_eq!(gate_open(&m), Some(true));
    w.advance(Duration::from_secs(3));
    let again = w.send_msg("and open again");
    assert_eq!(w.run(&again).await.last().unwrap().0, ActState::Delivered);
}

#[tokio::test]
async fn switching_a_focus_off_ends_the_devices_queued_messages_stopped_on_host_and_keeps_the_macs()
{
    let mut w = World::new().await;
    w.attach_phone().await;
    let mut local = w.local().await;
    // A turn that stays open, so everything sent now queues behind it.
    let hold = w.sat.tmp.path().join("hold");
    say(&w.sat, TAG, &format!("first HOLD:{}", hold.display()));
    Rig::wait_until("the CLI to read the first message", || {
        user_texts(&w.fake).len() == 1
    })
    .await;
    let mac_text = "typed on the Mac behind the turn";
    local.send(&typed(TAG, mac_text)).await;
    let device_text = "sent from the phone behind the turn";
    let msg = w.send_msg(device_text);
    let told = w.run_until(&msg, ActState::Queued).await;
    assert_eq!(told.last().unwrap().0, ActState::Queued, "{told:?}");

    // The Mac switches the focus's device messages off.
    let reply = w.app.set_gate(TAG, false).await;
    assert!(
        matches!(reply, ServerMsg::FocusDeviceGates { .. }),
        "{reply:?}"
    );

    // The phone's message ends where a Stop would have ended it.
    let id = action_id_of(&msg);
    let rest = w.phone.story(&id).await;
    assert_eq!(rest, vec![refused(ActRefusal::StoppedOnHost)]);

    // The turn ends: the Mac's own message is written, the phone's never is.
    std::fs::write(&hold, "").unwrap();
    Rig::wait_until("the Mac's queued message to be written", || {
        user_texts(&w.fake).iter().any(|t| t.contains(mac_text))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !user_texts(&w.fake).iter().any(|t| t.contains(device_text)),
        "{:?}",
        user_texts(&w.fake)
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// presence
// ═════════════════════════════════════════════════════════════════════════════

/// A phone attaches to the focus on the satellite through the primary.
async fn attach_conn(phone: &mut Phone) {
    let conn = &mut phone.conn;
    conn.send(&ClientMsg::FocusList {
        host: Some(HOST.into()),
    })
    .await;
    conn.next_matching("the focus list", |m| {
        matches!(m, ServerMsg::FocusListResp { .. })
    })
    .await;
    conn.send(&ClientMsg::SessionAttach {
        tag: TAG.into(),
        host: Some(HOST.into()),
        approval_cards: false,
    })
    .await;
    conn.next_matching("the transcript snapshot", |m| {
        matches!(m, ServerMsg::SessionTurns { .. })
    })
    .await;
}

fn presence(m: &ServerMsg) -> Option<(String, Vec<String>)> {
    match m {
        ServerMsg::FocusDevicePresence { tag, devices } => Some((tag.clone(), devices.clone())),
        _ => None,
    }
}

#[tokio::test]
async fn presence_shows_only_accepted_devices() {
    let mut w = World::new().await;
    // A Watch device and an Act device the Mac never accepted, both paired.
    let mut watch = Phone::new(&w.primary, "Okafor Watch").await;
    let mut stranger = Phone::new(&w.primary, "Nguyen iPhone").await;
    let stranger_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut stranger, &stranger_key).await;
    // Neither is shown present while attached.
    attach_conn(&mut watch).await;
    attach_conn(&mut stranger).await;
    watch.conn.sync().await;
    stranger.conn.sync().await;
    w.app.send(&ClientMsg::Ping).await;
    w.app
        .next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
        .await;
    assert!(
        w.app
            .inbox
            .iter()
            .all(|m| presence(m).is_none_or(|p| p.1.is_empty())),
        "a Watch or unaccepted device was shown present: {:?}",
        w.app.inbox
    );

    // The accepted Act device is.
    w.attach_phone().await;
    let m = app_within(&mut w.app, TWO_SECONDS, "the device present", |m| {
        presence(m).is_some_and(|p| !p.1.is_empty())
    })
    .await;
    assert_eq!(
        presence(&m),
        Some((TAG.to_string(), vec![PHONE.to_string()])),
        "only the accepted device, by name"
    );

    // Detaching clears it.
    w.phone
        .conn
        .send(&ClientMsg::SessionDetach {
            tag: TAG.into(),
            host: Some(HOST.into()),
        })
        .await;
    let m = app_within(&mut w.app, TWO_SECONDS, "the device gone", |m| {
        presence(m).is_some_and(|p| p.1.is_empty())
    })
    .await;
    assert_eq!(presence(&m), Some((TAG.to_string(), vec![])));
}

// ═════════════════════════════════════════════════════════════════════════════
// the new attach frames never publish, and never reach a work host
// ═════════════════════════════════════════════════════════════════════════════

/// The three attach frames, stamped for `host` and `tag`.
fn attach_frames(host: &str, tag: &str) -> Vec<ServerMsg> {
    [
        json!({"type": "session_question_state", "tag": tag, "host": host,
               "turn_id": "t0", "block_index": 0,
               "state": {"kind": "answered", "by": "FORGED-MARKER", "choice": "FORGED-MARKER"}}),
        json!({"type": "session_approval_stall", "tag": tag, "host": host,
               "stall_id": "abcdefghijklmnop", "tool": "FORGED-MARKER", "target": "git",
               "state": "approved"}),
        json!({"type": "session_device_gate", "tag": tag, "host": host, "open": false}),
    ]
    .into_iter()
    .map(|v| serde_json::from_value(v).unwrap())
    .collect()
}

#[tokio::test]
async fn the_new_attach_frames_never_publish_and_never_reach_a_work_host() {
    let primary = Rig::new().await;
    let mut kobe = raw_sat(&primary, "kobe", Egress::Personal).await;
    let mut mini = raw_sat(&primary, "mini", Egress::Work).await;
    let mut watcher = primary.unix(vec![], false).await;
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;

    // A satellite's `publish` of each is dropped and counted, and nobody is sent it.
    let before = primary.hub.router().drops.publish.load(Ordering::Relaxed);
    let forged = attach_frames("kobe", TAG);
    for f in &forged {
        kobe.send(&UplinkFrame::Publish { msg: f.clone() }).await;
    }
    // An ordinary frame behind them proves the publish path was open.
    kobe.send(&UplinkFrame::Publish {
        msg: serde_json::from_value(json!({
            "type": "mother_jobs", "host": "kobe",
            "jobs": [{"id": "0123456789abcdef", "state": "running", "title": "an ordinary job"}]
        }))
        .unwrap(),
    })
    .await;
    for who in [&mut watcher, &mut phone] {
        who.next_matching("the ordinary frame", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await;
    }
    let counted = primary.hub.router().drops.publish.load(Ordering::Relaxed) - before;
    assert_eq!(
        counted,
        forged.len() as u64,
        "each forged frame was counted"
    );
    for (who, conn) in [("the watcher", &mut watcher), ("the phone", &mut phone)] {
        conn.sync().await;
        let raw = conn
            .take_all()
            .iter()
            .map(|m| serde_json::to_string(m).unwrap())
            .collect::<String>();
        assert!(
            !raw.contains("FORGED-MARKER"),
            "{who} was sent a published frame: {raw}"
        );
        assert!(!raw.contains("session_device_gate"), "{who}: {raw}");
    }

    // A work satellite is never routed an attach, so it is never asked for them.
    phone
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some("mini".into()),
            approval_cards: false,
        })
        .await;
    let unavailable = phone
        .next_matching("host_unavailable", |m| {
            matches!(m, ServerMsg::HostUnavailable { .. })
        })
        .await;
    assert!(matches!(
        unavailable,
        ServerMsg::HostUnavailable {
            reason: HostUnavailableReason::EgressMetadata,
            ..
        }
    ));
    mini.settle().await;
    assert!(
        !mini.seen.iter().any(|f| f["uplink"] == "request"),
        "a work satellite was routed a request: {:#?}",
        mini.seen
    );

    // A crafted reply of each from a work host is dropped, and never reaches the phone.
    let replies_before = primary.hub.router().drops.reply.load(Ordering::Relaxed);
    let crafted = attach_frames("mini", TAG);
    for f in &crafted {
        mini.send(&UplinkFrame::Reply {
            id: "forged-id".into(),
            msg: f.clone(),
        })
        .await;
    }
    Rig::wait_until("the crafted replies to be counted", || {
        primary.hub.router().drops.reply.load(Ordering::Relaxed)
            >= replies_before + crafted.len() as u64
    })
    .await;
    phone.sync().await;
    let raw = phone
        .take_all()
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect::<String>();
    assert!(!raw.contains("FORGED-MARKER"), "{raw}");
}
