// Shared by tests/act_approvals.rs and tests/approval_cards_privacy.rs through
// `include!`: the rig of tests/act_questions.rs (a real primary, a paired phone on
// Act accepted on a real personal satellite, that satellite's operator app, and a
// fake `claude` behind a focus), copied so the existing suites stay as they are.
// The including file declares `#[path = "support/ws_rig.rs"] mod rig; use rig::*;`.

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
    /// The satellite's open decisions (`nostromo.ask_decision`).
    decisions: Arc<Mutex<DecisionRegistry>>,
    tmp: TempDir,
}

fn setup_for(
    name: &str,
    url: String,
    token_path: PathBuf,
    egress: Egress,
    share_transcripts: bool,
) -> SatelliteSetup {
    setup_with(name, url, token_path, egress, share_transcripts, None)
}

/// What a world is built with beyond the defaults.
#[derive(Clone, Default)]
struct Opts {
    /// The approval broker's timeout (default: the real 15 minutes).
    timeout: Option<Duration>,
    /// This Mac does not share transcripts.
    no_transcripts: bool,
    /// The effective protected-repository list (default: the world's own two).
    phi_repos: Option<Vec<String>>,
    /// Perri's headless run (and through it her decision engine), wired into
    /// the satellite's session manager before its uplink binds, as `nostromd`
    /// wires it (`configure_perri_decisions`, `configure_perri_run`).
    perri_run: Option<Arc<nostromo::perri_run::PerriRunner>>,
}

fn setup_with(
    name: &str,
    url: String,
    token_path: PathBuf,
    egress: Egress,
    share_transcripts: bool,
    phi: Option<Vec<String>>,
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
        phi_repos: phi.unwrap_or_else(|| vec!["admin-portal".into(), "referral-monitor".into()]),
    }
}

/// A satellite dialing `url`.
fn start(url: String, token: &str, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    start_with(url, token, name, egress, share_transcripts, &Opts::default())
}

fn start_with(
    url: String,
    token: &str,
    name: &str,
    egress: Egress,
    share_transcripts: bool,
    opts: &Opts,
) -> Sat {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let broker = ApprovalBroker::new(
        AuditLog::open(&tmp.path().join("approvals")).unwrap(),
        BrokerParts {
            probe: Arc::new(|| Box::new(NoTmux)),
            settings: Arc::new(NoRules),
            timeout: opts.timeout.unwrap_or(nostromo::approvals::broker::APPROVAL_TIMEOUT),
            ..BrokerParts::system()
        },
    );
    let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
    mgr.configure_approvals(broker.clone());
    if let Some(runner) = &opts.perri_run {
        mgr.configure_perri_decisions(Arc::clone(runner.engine()));
        mgr.configure_perri_run(Arc::clone(runner));
    }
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
        setup_with(
            name,
            url,
            token_path,
            egress,
            share_transcripts,
            opts.phi_repos.clone(),
        ),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        Arc::clone(&decisions),
    );
    Sat {
        server,
        socket,
        session_mgr,
        broker,
        decisions,
        tmp,
    }
}

/// Enrol `name` on the primary and start a satellite dialing it.
async fn join(primary: &Rig, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    join_with(primary, name, egress, share_transcripts, &Opts::default()).await
}

async fn join_with(
    primary: &Rig,
    name: &str,
    egress: Egress,
    share_transcripts: bool,
    opts: &Opts,
) -> Sat {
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
    let sat = start_with(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        share_transcripts,
        opts,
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
    std::fs::create_dir_all(fake_dir.join("fixtures")).unwrap();
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' FAKE_CLAUDE_FIXTURE_DIR='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
            fake_dir.display(),
            fake_dir.join("fixtures").display()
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

/// Everything the fake CLI read on stdin as user messages' text, in order.
fn user_texts(fake_dir: &Path) -> Vec<String> {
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
        | ClientMsg::DeviceActAnswer { proof, .. }
        | ClientMsg::DeviceActApprove { proof, .. }
        | ClientMsg::DeviceActDecide { proof, .. } => proof.action_id.clone(),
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
        Self::new_with(Opts::default()).await
    }

    async fn new_with(opts: Opts) -> World {
        let primary = Rig::with_sessions().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join_with(&primary, HOST, Egress::Personal, !opts.no_transcripts, &opts).await;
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
