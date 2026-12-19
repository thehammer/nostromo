// Shared by tests/act_images.rs and tests/act_images_privacy.rs through
// `include!`: the rig of tests/act_send.rs (a real primary, a paired phone on
// Act accepted on a real personal satellite, that satellite's operator app, a
// fake `claude` behind a focus, a hand-written primary and a hand-written
// satellite socket), copied so the existing suite stays as it is, plus the
// pieces a picture send needs: tiny real PNG/JPEG bytes built here, and the
// signed body of `send_images` written out from the contract
// (`docs/device-act-images.md`), never asked of the daemon.
// The including file declares `#[path = "support/ws_rig.rs"] mod rig; use rig::*;`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use nostromo::ipc::act::images::{DeviceActImage, ImageMediaType, ImageSource};
use futures::{SinkExt, StreamExt};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::act::primary::ActReplyDrop;
use nostromo::ipc::act::{
    ActProof, ActRefusal, ActRosterEntry, ActState, ActTier, ActTierChange, ActivityEntry,
    ActivityKind,
};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{
    ClientMsg, HelloRole, QueueEntryKindWire, QueueEntryWire, QueueResultCode, ServerMsg, Topic,
    PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::{SentFrom, SessionState, Turn, TurnBlock, TurnDelta};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use nostromo::model::notes::NoteKind;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

/// What the daemon says when a local or routed peer sends a device verb.
const ONLY_FROM_THE_PRIMARY: &str = "device actions arrive only from the primary";

// ── a satellite (modelled on act_grant.rs) ────────────────────────────────────

struct Sat {
    server: Server,
    socket: PathBuf,
    session_mgr: Arc<Mutex<SessionManager>>,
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
    user_frames(fake_dir).iter().map(frame_text).collect()
}

/// Every user frame the fake CLI read, in order.
fn user_frames(fake_dir: &Path) -> Vec<Value> {
    stdin_frames(fake_dir)
        .into_iter()
        .filter(|f| f["type"] == "user")
        .collect()
}

/// A user frame's text: the plain string, or the text of its text blocks
/// (a frame with pictures is an array of blocks).
fn frame_text(f: &Value) -> String {
    let content = &f["message"]["content"];
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    content
        .as_array()
        .unwrap_or_else(|| panic!("a user frame with no content: {f}"))
        .iter()
        .filter(|b| b["type"] == "text")
        .map(|b| b["text"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A user frame's picture blocks: (media type, decoded bytes), in order.
fn frame_images(f: &Value) -> Vec<(String, Vec<u8>)> {
    f["message"]["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "image")
                .map(|b| {
                    assert_eq!(b["source"]["type"], "base64", "{b}");
                    (
                        b["source"]["media_type"].as_str().unwrap().to_string(),
                        STANDARD
                            .decode(b["source"]["data"].as_str().unwrap())
                            .expect("standard base64 in the image block"),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A user frame's block types, in order (`["text"]` for a plain string).
fn frame_block_types(f: &Value) -> Vec<String> {
    match f["message"]["content"].as_array() {
        Some(blocks) => blocks
            .iter()
            .map(|b| b["type"].as_str().unwrap_or_default().to_string())
            .collect(),
        None => vec!["text".to_string()],
    }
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

fn action_id(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceActSend { proof, .. } | ClientMsg::DeviceActStop { proof, .. } => {
            proof.action_id.clone()
        }
        other => panic!("not an action: {other:?}"),
    }
}

/// The same signed action, but addressed to another host or tag than it was
/// signed for.
fn readdressed(mut msg: ClientMsg, to_host: Option<&str>, to_tag: Option<&str>) -> ClientMsg {
    if let ClientMsg::DeviceActSend { host, tag, .. } | ClientMsg::DeviceActStop { host, tag, .. } =
        &mut msg
    {
        if let Some(h) = to_host {
            *host = h.to_string();
        }
        if let Some(t) = to_tag {
            *tag = t.to_string();
        }
    }
    msg
}

// ── what a device is told ─────────────────────────────────────────────────────

/// One `DeviceActResult`: the state, and the reason it carries.
type Outcome = (ActState, Option<ActRefusal>);

fn result_of(m: &ServerMsg, id: &str) -> Option<Outcome> {
    match m {
        ServerMsg::DeviceActResult {
            action_id,
            state,
            reason,
            ..
        } if action_id == id => Some((*state, *reason)),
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
            | ActState::Lost
    )
}

fn refused(reason: ActRefusal) -> Vec<Outcome> {
    vec![(ActState::Refused, Some(reason))]
}

// ── a phone on the primary ────────────────────────────────────────────────────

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
            out.push(outcome);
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
            out.push(outcome);
            if outcome.0 == state {
                return out;
            }
        }
    }

    /// Every result the primary has sent this phone by now, for any action.
    async fn results_so_far(&mut self) -> Vec<(String, Outcome)> {
        self.conn.sync().await;
        self.conn
            .take_all()
            .iter()
            .filter_map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    ..
                } => Some((action_id.clone(), (*state, *reason))),
                _ => None,
            })
            .collect()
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

/// What a satellite's operator app is shown: the device ids pending and accepted.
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

    /// Watch `tag`'s message queue; the entries of the first snapshot.
    async fn watch_queue(&mut self, tag: &str) -> Vec<QueueEntryWire> {
        self.send(&ClientMsg::SessionQueueWatch { tag: tag.into() })
            .await;
        self.queue_until("the first queue snapshot", |_| true).await
    }

    /// Follow the queue snapshots until one satisfies `pred`; its entries.
    async fn queue_until(
        &mut self,
        what: &str,
        pred: impl Fn(&[QueueEntryWire]) -> bool,
    ) -> Vec<QueueEntryWire> {
        loop {
            let m = self
                .next_matching(what, |m| matches!(m, ServerMsg::SessionQueue { .. }))
                .await;
            if let ServerMsg::SessionQueue { entries, .. } = m {
                if pred(&entries) {
                    return entries;
                }
            }
        }
    }

    /// Take a queued message back, as the operator app (with its nonce).
    async fn take_back(&mut self, tag: &str, id: &str) -> (QueueResultCode, Option<String>) {
        let (code, text, _) = self.take_back_all(tag, id).await;
        (code, text)
    }

    /// A take-back, with the picture paths it hands back.
    async fn take_back_all(
        &mut self,
        tag: &str,
        id: &str,
    ) -> (QueueResultCode, Option<String>, Vec<String>) {
        let rid = request_id();
        self.send(&ClientMsg::SessionQueueTakeBack {
            tag: tag.into(),
            id: id.into(),
            request_id: rid.clone(),
            operator_nonce: Some(self.nonce.clone()),
        })
        .await;
        let m = self
            .next_matching("the answer to the take-back", move |m| {
                matches!(m, ServerMsg::SessionQueueResult { request_id, .. } if *request_id == rid)
            })
            .await;
        match m {
            ServerMsg::SessionQueueResult {
                code, text, images, ..
            } => (code, text, images),
            _ => unreachable!(),
        }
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

// ── a crafted primary (modelled on act_grant.rs) ──────────────────────────────

/// A bare WebSocket server standing in for a primary: it records what the
/// satellite sends and can send anything down.
struct FakePrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    to_sat: tokio::sync::mpsc::UnboundedSender<String>,
}

/// What the test sends a fake primary to make it drop the satellite's socket.
const KICK: &str = "__kick__";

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
                        if down_frame == KICK {
                            // The connection drops; the satellite redials.
                            f2.lock().unwrap().push(json!({"kicked": true}));
                            let _ = ws.close(None).await;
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

    /// A roster from one primary boot whose sequence rises on every call.
    fn send_roster(&self, devices: Vec<ActRosterEntry>) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.send(&UplinkFrame::Server {
            msg: ServerMsg::DeviceActRoster {
                boot: "test-boot".to_string(),
                seq: SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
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

    /// Everything the satellite has answered (`act_reply`) about action `id`.
    fn replies_about(&self, id: &str) -> Vec<Outcome> {
        self.frames()
            .iter()
            .filter(|f| {
                f["uplink"] == "act_reply"
                    && f["msg"]["type"] == "device_act_result"
                    && f["msg"]["action_id"] == id
            })
            .map(|f| {
                (
                    serde_json::from_value(f["msg"]["state"].clone()).expect("a state"),
                    serde_json::from_value(f["msg"]["reason"].clone()).expect("a reason"),
                )
            })
            .collect()
    }

    fn act_replies(&self) -> usize {
        self.frames()
            .iter()
            .filter(|f| f["uplink"] == "act_reply")
            .count()
    }
}

// ── the worlds the tests run in ───────────────────────────────────────────────

/// A satellite beyond the first, with its operator app. Its sessions end with it.
struct Extra {
    _sessions: SatelliteSessions,
    sat: Sat,
    /// Kept open: the operator app stays connected for as long as the world lasts.
    #[allow(dead_code)]
    app: App,
}

/// A real primary, a paired phone on Act (accepted on the satellite `sat` with
/// its operator app), and the bookkeeping to move every daemon's Act clock
/// together.
struct World {
    // Declared first, so the sessions end while the rig's environment lock is held.
    _sessions: Option<SatelliteSessions>,
    phone: Phone,
    key: DeviceKey,
    app: App,
    extras: Vec<Extra>,
    sat: Sat,
    primary: Rig,
    /// How far every Act clock has been moved ahead of the real one.
    ahead: Duration,
}

impl World {
    /// With sessions: the process environment is this test's own and focuses
    /// can run a fake `claude`.
    async fn new(sessions: bool) -> World {
        Self::build(sessions, true).await
    }

    /// `accepted`: whether the satellite's human accepts the device.
    async fn build(sessions: bool, accepted: bool) -> World {
        let primary = if sessions {
            Rig::with_sessions().await
        } else {
            Rig::new().await
        };
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join(&primary, "sat", Egress::Personal, true).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, "Rivera iPhone").await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        if accepted {
            app.accept_and_check(&phone.id, &key, true).await;
            phone
                .state("the host accepting", |s| s.hosts == ["sat"])
                .await;
        }
        let guard = sessions.then(|| SatelliteSessions(Arc::clone(&sat.session_mgr)));
        World {
            _sessions: guard,
            phone,
            key,
            app,
            extras: Vec::new(),
            sat,
            primary,
            ahead: Duration::ZERO,
        }
    }

    /// Another personal satellite, with the device accepted on it too.
    async fn add_satellite(&mut self, name: &str, share_transcripts: bool) -> usize {
        let sat = join(&self.primary, name, Egress::Personal, share_transcripts).await;
        let mut app = App::connect(&sat.socket).await;
        app.accept_and_check(&self.phone.id, &self.key, true).await;
        let host = name.to_string();
        self.phone
            .state("the new host accepting", |s| s.hosts.contains(&host))
            .await;
        self.extras.push(Extra {
            _sessions: SatelliteSessions(Arc::clone(&sat.session_mgr)),
            sat,
            app,
        });
        self.extras.len() - 1
    }

    /// The time a phone with a correct clock stamps an action with now.
    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    /// Move the Act clock of the primary and of every satellite forward.
    fn advance(&mut self, by: Duration) {
        self.primary.server.advance_act_clock(by);
        self.sat.server.advance_act_clock(by);
        for e in &self.extras {
            e.sat.server.advance_act_clock(by);
        }
        self.ahead += by;
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    /// A message to `tag` on the satellite `sat`, signed by the device now.
    fn send_msg(&self, tag: &str, text: &str) -> ClientMsg {
        self.signer().send("sat", tag, text, self.now_ms())
    }

    /// A Stop of `tag` on `sat`, signed by the device now.
    fn stop_msg(&self, tag: &str, turn_id: Option<&str>) -> ClientMsg {
        self.signer().stop("sat", tag, turn_id, self.now_ms())
    }

    /// Send `msg` as the phone; its action id.
    async fn fire(&mut self, msg: &ClientMsg) -> String {
        self.phone.conn.send(msg).await;
        action_id(msg)
    }

    /// Send `msg` as the phone and read what it is told, to the last word.
    async fn run(&mut self, msg: &ClientMsg) -> Vec<Outcome> {
        let id = self.fire(msg).await;
        self.phone.story(&id).await
    }

    /// A local client on the satellite, attached to `tag`'s transcript.
    async fn attach(&self, tag: &str) -> Conn {
        let mut c = Rig::unix_at(&self.sat.socket, vec![]).await;
        c.send(&ClientMsg::SessionAttach {
            tag: tag.into(),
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

    /// The turns of `tag` as a client attaching now is shown them.
    async fn snapshot(&self, tag: &str) -> Vec<Turn> {
        let mut c = Rig::unix_at(&self.sat.socket, vec![]).await;
        c.send(&ClientMsg::SessionAttach {
            tag: tag.into(),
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

    /// The phone's connection dies before it reads anything.
    async fn lose_the_phones_connection(&mut self) {
        let idle = self.primary.pairing_socket().await;
        drop(std::mem::replace(&mut self.phone.conn, idle));
    }

    async fn reconnect_the_phone(&mut self) {
        self.phone.conn = self.primary.device(&self.phone.token, &[], vec![]).await;
    }
}

/// A real satellite behind a hand-written primary, with `dev_fake` accepted (or
/// only on the roster): what a satellite does with an `act` frame the primary
/// never checked.
struct FakeWorld {
    // Declared first, so the session ends while the environment lock is held.
    _sessions: Option<SatelliteSessions>,
    fake: FakePrimary,
    sat: Sat,
    app: App,
    key: DeviceKey,
    device_id: String,
    ahead: Duration,
    /// The fake CLI's directory, with a session.
    cli: Option<PathBuf>,
    /// With a session: a rig held only for the process environment (its own
    /// primary is idle), so the fake `claude` is this test's alone.
    _env: Option<Rig>,
}

impl FakeWorld {
    async fn new(accepted: bool) -> FakeWorld {
        Self::build(accepted, false).await
    }

    /// With an idle fake CLI behind `cody-1`.
    async fn with_session() -> FakeWorld {
        Self::build(true, true).await
    }

    async fn build(accepted: bool, session: bool) -> FakeWorld {
        let env = if session {
            Some(Rig::with_sessions().await)
        } else {
            None
        };
        install_log_capture();
        let fake = fake_primary().await;
        let sat = start(fake.url(), "tok", "sat", Egress::Personal, true);
        fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
            .await;
        open_registry(&sat, &[("cody-1", "/code/blog")]);
        let mut app = App::connect(&sat.socket).await;
        let key = DeviceKey::new();
        let device_id = "dev_fake".to_string();
        fake.send_roster(vec![roster_entry(&device_id, "Fake Phone", &key)]);
        let id = device_id.clone();
        app.wait_view("pending", |v| v.lists_pending(&id)).await;
        if accepted {
            app.accept(&device_id, &key.key_id(), true).await;
            assert!(sat.server.device_accepted(&device_id).is_some());
            fake.wait_for_report_of(&device_id, &key.key_id()).await;
        }
        let cli = session.then(|| spawn_fake_session(&sat, "cody-1"));
        FakeWorld {
            _sessions: session.then(|| SatelliteSessions(Arc::clone(&sat.session_mgr))),
            fake,
            sat,
            app,
            key,
            device_id,
            ahead: Duration::ZERO,
            cli,
            _env: env,
        }
    }

    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    /// Move only the satellite's Act clock.
    fn advance_satellite(&mut self, by: Duration) {
        self.sat.server.advance_act_clock(by);
        self.ahead += by;
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.device_id)
    }

    /// Hand the satellite an `act` frame as the primary would, and read what it
    /// answers to its last word.
    async fn run(&self, msg: &ClientMsg) -> Vec<Outcome> {
        self.fake.send(&UplinkFrame::Act {
            id: "forwarded".into(),
            device_id: self.device_id.clone(),
            msg: msg.clone(), client_build: None, });
        let id = action_id(msg);
        self.last_word(&id).await
    }

    /// [`FakeWorld::run`] for a picture send as it was written on the wire.
    async fn run_pics(&self, send: &PicSend) -> Vec<Outcome> {
        self.fake.send_raw(act_frame_json(&self.device_id, &send.json));
        self.last_word(&send.action_id).await
    }

    async fn last_word(&self, id: &str) -> Vec<Outcome> {
        Rig::wait_until("the satellite's last word on the action", || {
            self.fake.replies_about(id).iter().any(|o| is_final(o.0))
        })
        .await;
        self.fake.replies_about(id)
    }

    /// Where this satellite stages pictures (beside its Device activity log).
    fn images_dir(&self) -> PathBuf {
        images_dir_of(&self.sat)
    }
}

/// An uplink `act` frame carrying `msg` (raw JSON) for `device_id`.
fn act_frame_json(device_id: &str, msg: &Value) -> String {
    let mut frame = serde_json::to_value(UplinkFrame::Act {
        id: "forwarded".into(),
        device_id: device_id.to_string(),
        msg: ClientMsg::Ping, client_build: None, })
    .unwrap();
    frame["msg"] = msg.clone();
    frame.to_string()
}

/// Where a satellite stages a device's pictures: `device-images/` beside its
/// Device activity log (which sits beside its tag key).
fn images_dir_of(sat: &Sat) -> PathBuf {
    sat.tmp.path().join("device-images")
}

/// The files staged in `dir` (no temp files), sorted.
fn staged(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    files
}

// ── pictures ──────────────────────────────────────────────────────────────────

/// CRC-32 (IEEE), as a PNG chunk carries it.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = (data.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(data);
    let mut covered = kind.to_vec();
    covered.extend_from_slice(data);
    v.extend_from_slice(&crc32(&covered).to_be_bytes());
    v
}

/// A real PNG of `w` x `h` black RGB pixels (signature, IHDR, the `extra`
/// chunks, IDAT as a stored zlib stream, IEND). A few hundred bytes for a
/// small picture.
fn png_with(w: u32, h: u32, extra: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, no interlace
    v.extend(png_chunk(b"IHDR", &ihdr));
    for chunk in extra {
        v.extend_from_slice(chunk);
    }
    let row = 1 + 3 * w as usize;
    let raw_len = row * h as usize;
    let raw = if raw_len <= 65_535 {
        vec![0u8; raw_len]
    } else {
        // Too big for one stored block: the header is what is under test.
        vec![0u8; row.min(65_535)]
    };
    let mut z = vec![0x78, 0x01, 0x01];
    z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    z.extend_from_slice(&raw);
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    v.extend(png_chunk(b"IDAT", &z));
    v.extend(png_chunk(b"IEND", &[]));
    v
}

fn png(w: u32, h: u32) -> Vec<u8> {
    png_with(w, h, &[])
}

/// A PNG whose `tEXt` chunk says `text` (a canary rides in it).
fn png_with_text(text: &str) -> Vec<u8> {
    let mut data = b"Comment\0".to_vec();
    data.extend_from_slice(text.as_bytes());
    png_with(4, 4, &[png_chunk(b"tEXt", &data)])
}

/// A real baseline JPEG header of `w` x `h`: SOI, APP0 (JFIF), SOF0 with the
/// dimensions, SOS with a few scan bytes, EOI.
fn jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    v.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    v.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]);
    v.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

/// A tiny GIF: a picture the daemon does not take.
fn gif() -> Vec<u8> {
    let mut v = b"GIF89a".to_vec();
    v.extend_from_slice(&[0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00]);
    v.extend_from_slice(&[0, 0, 0, 0xFF, 0xFF, 0xFF]);
    v.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
    v
}

/// `bytes` grown to exactly `len` with zeros after the end marker (as a real
/// file with trailing bytes is): the header is unchanged.
fn padded(mut bytes: Vec<u8>, len: usize) -> Vec<u8> {
    assert!(bytes.len() <= len);
    bytes.resize(len, 0);
    bytes
}

/// One picture as the phone sends it: the media type and source exactly as
/// written on the wire (one the daemon does not know too), and the bytes.
#[derive(Clone)]
struct Pic {
    media_type: &'static str,
    source: &'static str,
    bytes: Vec<u8>,
}

impl Pic {
    fn new(media_type: &'static str, source: &'static str, bytes: Vec<u8>) -> Pic {
        Pic {
            media_type,
            source,
            bytes,
        }
    }

    fn png(source: &'static str) -> Pic {
        Pic::new("image/png", source, png(2, 3))
    }

    fn jpeg(source: &'static str) -> Pic {
        Pic::new("image/jpeg", source, jpeg(40, 30))
    }

    /// Standard base64, padded: what the wire carries.
    fn b64(&self) -> String {
        STANDARD.encode(&self.bytes)
    }

    fn wire_json(&self) -> Value {
        json!({"media_type": self.media_type, "source": self.source, "data": self.b64()})
    }

    /// The daemon's own type (an unknown media type or source decodes to
    /// `Unknown`).
    fn wire(&self) -> DeviceActImage {
        serde_json::from_value(self.wire_json()).unwrap()
    }
}

/// The signed body of a send with pictures, from the contract:
/// `nostromo-act-send-images/1\n{count}\n`, one
/// `{media_type}\t{source}\t{byte_len}\t{b64url_nopad(sha256(bytes))}\n` per
/// picture in wire order, then the text.
fn pictures_body(text: &str, pics: &[Pic]) -> Vec<u8> {
    let mut s = format!("nostromo-act-send-images/1\n{}\n", pics.len());
    for p in pics {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            p.media_type,
            p.source,
            p.bytes.len(),
            URL_SAFE_NO_PAD.encode(Sha256::digest(&p.bytes))
        ));
    }
    s.push_str(text);
    s.into_bytes()
}

/// A signed send as raw JSON (so a media type or source the daemon does not
/// know goes on the wire as written), with its action id.
#[derive(Clone)]
struct PicSend {
    json: Value,
    action_id: String,
}

impl PicSend {
    fn text(&self) -> String {
        self.json.to_string()
    }

    /// The same envelope with other pictures (signed for the first ones).
    fn with_pics(&self, pics: &[Pic]) -> PicSend {
        let mut s = self.clone();
        if pics.is_empty() {
            s.json.as_object_mut().unwrap().remove("images");
        } else {
            s.json["images"] = Value::Array(pics.iter().map(Pic::wire_json).collect());
        }
        s
    }
}

impl<'k> Signer<'k> {
    /// A picture send signed as the contract says: kind `send_images` over
    /// [`pictures_body`].
    fn pics(&self, host: &str, tag: &str, text: &str, pics: &[Pic], at_ms: u64) -> PicSend {
        self.pics_signed_as(host, tag, text, pics, "send_images", &pictures_body(text, pics), at_ms)
    }

    /// A send carrying `pics` whose signature is over `kind` and `body`,
    /// whatever they are.
    #[allow(clippy::too_many_arguments)]
    fn pics_signed_as(
        &self,
        host: &str,
        tag: &str,
        text: &str,
        pics: &[Pic],
        kind: &str,
        body: &[u8],
        at_ms: u64,
    ) -> PicSend {
        let id = fresh_action_id();
        let proof = self.proof(kind, host, tag, body, &id, at_ms);
        let mut json = json!({
            "type": "device_act_send", "host": host, "tag": tag, "text": text,
            "proof": proof,
        });
        if !pics.is_empty() {
            json["images"] = Value::Array(pics.iter().map(Pic::wire_json).collect());
        }
        PicSend {
            json,
            action_id: id,
        }
    }
}

impl FakePrimary {
    fn send_raw(&self, text: String) {
        self.to_sat.send(text).unwrap();
    }

    /// Drop the satellite's socket: it redials.
    fn kick(&self) {
        self.to_sat.send(KICK.to_string()).unwrap();
    }
}

impl World {
    /// A picture send to `tag` on `sat`, signed by the device now.
    fn pics_msg(&self, tag: &str, text: &str, pics: &[Pic]) -> PicSend {
        self.signer().pics("sat", tag, text, pics, self.now_ms())
    }

    /// Send a picture send as the phone and read what it is told, to the last word.
    async fn run_pics(&mut self, send: &PicSend) -> Vec<Outcome> {
        self.fire_pics(send).await;
        self.phone.story(&send.action_id).await
    }

    async fn fire_pics(&mut self, send: &PicSend) -> String {
        self.phone.conn.send_text(send.text()).await;
        send.action_id.clone()
    }

    fn images_dir(&self) -> PathBuf {
        images_dir_of(&self.sat)
    }
}

impl App {
    /// Switch device messages to `tag` on or off on this Mac (with the app's
    /// nonce); waits for the list that shows the change.
    async fn set_gate(&mut self, tag: &str, open: bool) {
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
            operator_nonce: Some(self.nonce.clone()),
        })
        .await;
        let tag = tag.to_string();
        let answer = self
            .next_matching("the answer to the switch", move |m| {
                matches!(m, ServerMsg::FocusDeviceGates { closed } if closed.contains(&tag) != open)
                    || matches!(m, ServerMsg::DeviceAdminError { request_id: r, .. } if *r == rid)
            })
            .await;
        assert!(
            matches!(answer, ServerMsg::FocusDeviceGates { .. }),
            "{answer:?}"
        );
    }
}

/// [`spawn_fake_session`] whose fake reads the login from `auth_file` on each
/// user message (`expired` makes the turn fail as a Claude sign-in failure).
fn spawn_fake_session_with_auth(sat: &Sat, tag: &str, auth_file: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = sat.tmp.path().join(format!("fake-{tag}"));
    std::fs::create_dir_all(&fake_dir).unwrap();
    let wrapper = fake_dir.join("claude");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' FAKE_CLAUDE_AUTH_FILE='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
            fake_dir.display(),
            auth_file.display()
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
