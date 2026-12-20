// Shared by tests/agent_visuals_privacy.rs and tests/agent_visuals_relay.rs
// through `include!`: the world of the agent-visuals wire (V-S1 D2), copied
// from the rigs of tests/uplink_chat.rs, tests/act_images_world.rs and
// tests/agent_visuals_tool.rs so those stay as they are.
//
// * `World`: a real primary (device hub, router, replay rings), a real personal
//   satellite "kobe" (its own `VisualStore`, `Server::set_uplink_visuals`, a
//   hermetic fake `claude` behind the focus), an optional real work satellite
//   "sendai", two paired iPhones, the primary's Mac app, and the real
//   `nostromo.show_picture` tool wired to kobe's store and to the very flag
//   kobe's uplink raises (C1).
// * `RawWorld`: a primary with a hand-written satellite socket, to answer a
//   Show as a misbehaving host would.
// * `FakePrimary`: a hand-written primary whose `Welcome` the test chooses.
//
// The including file declares `#[path = "support/ws_rig.rs"] mod rig; use rig::*;`
// and `#[path = "support/visual_sources.rs"] mod make;`, and imports nothing
// this file imports.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use futures::{SinkExt, StreamExt};
use nostromo::approvals::audit::AuditLog;
use nostromo::approvals::broker::{ApprovalBroker, BrokerParts};
use nostromo::approvals::guard::{PaneInfo, PaneProbe, ProbeError, TmuxSocket};
use nostromo::approvals::request::{AskRule, SettingsSource};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::act::ActTier;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{
    ClientMsg, FocusMeta, HelloRole, ServerMsg, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::seq::Replay;
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
use nostromo::ipc::uplink::{UplinkTimings, UplinkVisuals};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::visual_wire::VisualUnavailableReason;
use nostromo::ipc::SessionManager;
use nostromo::mcp::tools::show_picture::show_picture;
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, VisualPolicy};
use nostromo::model::notes::NoteKind;
use nostromo::visuals::encode::{Encoded, Media};
use nostromo::visuals::store::{VisualMeta, VisualStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

/// The personal satellite, the work satellite and the focus tag of the tests.
const HOST: &str = "kobe";
const WORK_HOST: &str = "sendai";
const TAG: &str = "coordinator";

/// The tool as the CLI presents it.
const TOOL: &str = "mcp__nostromo__nostromo_show_picture";

const MIB: usize = 1024 * 1024;

/// Well-formed ids for the tests that never touch a store.
const VID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";

// ── pictures and canaries ─────────────────────────────────────────────────────

/// A canary assembled at run time: the literal is not in this file.
fn canary() -> String {
    format!(
        "CANARY-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    )
}

/// A picture whose pixels are noise seeded per call: its PNG body is unique to
/// it, so a run of its bytes (or of its base64) is a fingerprint.
struct Pic {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

fn noise_pic(width: u32, height: u32) -> Pic {
    let mut x = u64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap()) | 1;
    let raw: Vec<u8> = (0..(width as usize * height as usize * 3))
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    let img = image::RgbImage::from_raw(width, height, raw).unwrap();
    Pic {
        bytes: make::png(&img),
        width,
        height,
    }
}

/// The folder and file a picture is shown from: both carry the canary.
struct Tree {
    canary: String,
    dir: TempDir,
    file: PathBuf,
}

fn picture_tree(canary: &str, pic: &Pic) -> Tree {
    let dir = tempfile::Builder::new()
        .prefix(&format!("{canary}-dir-"))
        .tempdir()
        .unwrap();
    let file = dir.path().join(format!("{canary}-pic-0001.png"));
    std::fs::write(&file, &pic.bytes).unwrap();
    Tree {
        canary: canary.to_string(),
        dir,
        file,
    }
}

/// What a channel is searched for: the canary, and runs of the delivered
/// picture (raw, and as the base64 a frame or a log line would carry).
struct Needles {
    canary: String,
    raw: Vec<Vec<u8>>,
    b64: Vec<String>,
}

impl Needles {
    fn new(canary: &str, delivered: &[u8]) -> Needles {
        assert!(delivered.len() > 400, "a picture with runs worth searching");
        let raw = [4usize, 2]
            .iter()
            .map(|d| {
                let at = delivered.len() / d - 12;
                delivered[at..at + 24].to_vec()
            })
            .collect();
        let encoded = STANDARD.encode(delivered);
        let b64 = [4usize, 2]
            .iter()
            .map(|d| {
                let at = encoded.len() / d - 20;
                encoded[at..at + 40].to_string()
            })
            .collect();
        Needles {
            canary: canary.to_string(),
            raw,
            b64,
        }
    }

    fn in_text(&self, text: &str) -> bool {
        text.contains(&self.canary) || self.b64.iter().any(|w| text.contains(w))
    }

    fn in_bytes(&self, bytes: &[u8]) -> bool {
        let found = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        found(self.canary.as_bytes())
            || self.raw.iter().any(|n| found(n))
            || self.b64.iter().any(|n| found(n.as_bytes()))
    }

    /// The frames (or log lines) that hold a needle, shortened.
    fn leaks<'a>(&self, frames: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        frames
            .into_iter()
            .filter(|f| self.in_text(f))
            .map(|f| f.chars().take(300).collect())
            .collect()
    }

    /// The files under `dir` whose name or bytes hold a needle.
    fn leaking_files(&self, dir: &Path) -> Vec<PathBuf> {
        let mut all = Vec::new();
        files_under(dir, &mut all);
        all.into_iter()
            .filter(|p| {
                p.to_string_lossy().contains(&self.canary)
                    || std::fs::read(p).map(|b| self.in_bytes(&b)).unwrap_or(false)
            })
            .collect()
    }
}

/// Every file under `dir` (recursively).
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Every frame a topic's replay ring holds, in both views.
fn ring_frames(server: &Server) -> Vec<String> {
    let seq = server.seq();
    let mut out = Vec::new();
    for topic in seq.latest_all().keys() {
        for network in [false, true] {
            if let Replay::Messages(stamped) = seq.replay(topic, 0, network) {
                out.extend(
                    stamped
                        .iter()
                        .map(|s| serde_json::to_string(&s.msg).unwrap()),
                );
            }
        }
    }
    out
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>) -> Vec<String> {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => return out,
        }
    }
}

/// Everything a connection was sent, as the daemon wrote it.
async fn frames_of(c: &mut Conn) -> Vec<String> {
    c.sync().await;
    c.take_all();
    c.raw.clone()
}

/// Nothing more is wanted for `window`; then what arrived (a sync reads it).
async fn quiet_then_sync(conn: &mut Conn, window: Duration) -> Vec<ServerMsg> {
    tokio::time::sleep(window).await;
    conn.sync().await;
    conn.take_all()
}

/// Poll `cond` until it holds (or fail after `within`).
async fn wait_for(what: &str, within: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

// ── the store's side: what the tool would have offered ────────────────────────

fn offer_direct(store: &VisualStore, tag: &str, turn_key: u64, pic: &Pic) -> VisualMeta {
    store
        .offer(
            tag,
            turn_key,
            &Encoded {
                width: pic.width,
                height: pic.height,
                media: Media::Png,
                bytes: pic.bytes.clone(),
            },
        )
        .expect("the picture is stored")
}

/// The success reply of the tool, as the CLI hands it to the agent (C5).
fn tool_success(meta: &VisualMeta, title: Option<&str>, description: &str) -> Value {
    let mut v = json!({
        "ok": true,
        "visual_id": meta.visual_id,
        "width": meta.width,
        "height": meta.height,
        "bytes": meta.bytes,
        "media_type": meta.media_type,
        "expires_at": meta.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "message": "Offered to the operator's devices.",
        "description": description,
    });
    if let Some(t) = title {
        v["title"] = json!(t);
    }
    v
}

// ── stream-json lines for the fake `claude` to replay ─────────────────────────

static LINES: AtomicU64 = AtomicU64::new(1);

fn uid() -> String {
    format!(
        "00000000-0000-4000-8000-{:012}",
        LINES.fetch_add(1, Ordering::SeqCst)
    )
}

const STAMP: &str = "2026-12-19T20:41:05.000Z";

fn assistant_line(content: Value) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "id": format!("msg_{}", uid()), "type": "message", "role": "assistant",
            "model": "claude-haiku-4-5", "content": content, "stop_reason": null,
            "stop_sequence": null, "usage": {"input_tokens": 10, "output_tokens": 5},
        },
        "parent_tool_use_id": null, "session_id": "fake-session", "uuid": uid(),
        "timestamp": STAMP,
    })
}

fn text_line(text: &str) -> Value {
    assistant_line(json!([{"type": "text", "text": text}]))
}

fn tool_line(id: &str, name: &str, input: Value) -> Value {
    assistant_line(json!([{"type": "tool_use", "id": id, "name": name, "input": input}]))
}

fn result_line(id: &str, content: &str, is_error: bool) -> Value {
    json!({
        "type": "user",
        "message": {"role": "user", "content": [
            {"tool_use_id": id, "type": "tool_result", "content": content, "is_error": is_error}
        ]},
        "parent_tool_use_id": null, "session_id": "fake-session", "uuid": uid(),
        "timestamp": "2026-12-19T20:41:07.120Z",
    })
}

/// The call of the picture tool (the path carries the canary) and its result.
fn offer_lines(tool_use_id: &str, path: &Path, result: &Value) -> Vec<Value> {
    vec![
        text_line("Here is the sheet."),
        tool_line(
            tool_use_id,
            TOOL,
            json!({
                "path": path.to_string_lossy(),
                "description": result["description"],
                "title": result["title"],
            }),
        ),
        result_line(tool_use_id, &result.to_string(), false),
        text_line("It is on your devices."),
    ]
}

// ── a satellite ───────────────────────────────────────────────────────────────

struct Sat {
    server: Server,
    socket: PathBuf,
    session_mgr: Arc<Mutex<SessionManager>>,
    tmp: TempDir,
    /// The flag the uplink raises while the primary lists `agent_visuals_v1`.
    flag: Arc<AtomicBool>,
    store: Arc<VisualStore>,
    /// Seconds added to the store's clock.
    skew: Arc<AtomicI64>,
    egress: Egress,
    share_pictures: bool,
    share_transcripts: bool,
}

#[derive(Clone)]
struct SatOpts {
    share_pictures: bool,
    share_transcripts: bool,
    timings: Option<UplinkTimings>,
    /// The satellite holds the CLI's permission requests for its Mac app.
    approvals: bool,
}

impl Default for SatOpts {
    fn default() -> Self {
        SatOpts {
            share_pictures: true,
            share_transcripts: true,
            timings: None,
            approvals: false,
        }
    }
}

/// tmux as the approvals guard sees it: nothing.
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

fn default_phi() -> Vec<String> {
    vec!["admin-portal".into(), "referral-monitor".into()]
}

fn start_sat(url: String, token: &str, name: &str, egress: Egress, o: &SatOpts) -> Sat {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
    if o.approvals {
        mgr.configure_approvals(ApprovalBroker::new(
            AuditLog::open(&tmp.path().join("approvals")).unwrap(),
            BrokerParts {
                probe: Arc::new(|| Box::new(NoTmux)),
                settings: Arc::new(NoRules),
                ..BrokerParts::system()
            },
        ));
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

    let skew = Arc::new(AtomicI64::new(0));
    let clock_skew = Arc::clone(&skew);
    let store = Arc::new(VisualStore::open_with_clock(
        tmp.path().join("agent-visuals"),
        Arc::new(move || Utc::now() + chrono::Duration::seconds(clock_skew.load(Ordering::SeqCst))),
    ));
    let flag = Arc::new(AtomicBool::new(false));
    server.set_uplink_visuals(UplinkVisuals {
        primary_shows_visuals: Arc::clone(&flag),
        store: Arc::clone(&store),
        share_pictures: o.share_pictures,
    });
    let setup = SatelliteSetup {
        host: name.to_string(),
        uplink: UplinkConfig {
            share_pictures: o.share_pictures,
            url,
            token_path,
            egress,
            phi_repos: vec![],
            phi_repos_exempt: vec![],
            publish_topics: None,
            device_admin: SatelliteAdmin::Full,
            share_transcripts: o.share_transcripts,
            pin: None,
        },
        phi_repos: default_phi(),
    };
    let tag_key = tmp.path().join("tag-key");
    match o.timings {
        Some(timings) => server.bind_uplink_with_timings(
            setup,
            tag_key,
            Arc::clone(&session_mgr),
            perri,
            decisions,
            timings,
        ),
        None => server.bind_uplink(setup, tag_key, Arc::clone(&session_mgr), perri, decisions),
    }
    Sat {
        server,
        socket,
        session_mgr,
        tmp,
        flag,
        store,
        skew,
        egress,
        share_pictures: o.share_pictures,
        share_transcripts: o.share_transcripts,
    }
}

/// Enrol `name` on the primary, start a satellite dialing it, and wait until the
/// primary has admitted it and its Welcome (which lists the feature) was read.
async fn join(primary: &Rig, name: &str, egress: Egress, o: &SatOpts) -> Sat {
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
    let sat = start_sat(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        o,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    let flag = Arc::clone(&sat.flag);
    Rig::wait_until("the satellite to read the primary's Welcome", move || {
        flag.load(Ordering::SeqCst)
    })
    .await;
    sat
}

/// The real picture tool, wired to `sat`'s store, its focus registry and the
/// flag its uplink raises.
fn tool_state(sat: &Sat) -> McpSharedState {
    let (broadcast_tx, _rx) = tokio::sync::broadcast::channel(16);
    McpSharedState::for_daemon(DaemonMcpBackend {
        pane_registry: Arc::new(Mutex::new(PaneRegistry::with_store_path(
            sat.tmp.path().join("panes.json"),
        ))),
        session_mgr: Arc::clone(&sat.session_mgr),
        broadcast_tx,
        perri: nostromo::mcp::PerriDaemonState::default(),
        decisions: Arc::new(Mutex::new(DecisionRegistry::default())),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: PaneWritePolicy::default(),
        visuals: VisualPolicy {
            linked: true,
            egress: sat.egress,
            share_transcripts: sat.share_transcripts,
            share_pictures: sat.share_pictures,
            phi_repos: default_phi(),
            primary_shows_visuals: Arc::clone(&sat.flag),
            store: Arc::clone(&sat.store),
        },
    })
}

fn focus_json(tag: &str, path: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": "x", "agent_name": "cody", "is_built_in": false,
        "project_path": path,
    }))
    .unwrap()
}

/// Tell the satellite's daemon which focuses exist and where their projects live.
fn open_registry(sat: &Sat, focuses: &[(&str, &str)]) {
    sat.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(focuses.iter().map(|(t, p)| focus_json(t, p)).collect());
}

/// Ends a satellite's sessions and forgets the fake `claude` when the world
/// ends, however it ends (the primary rig's exclusive environment lock is still
/// held then: it is declared after this in the worlds, so it drops later).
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
/// the directory the fake logs into. Needs the environment to be this test's
/// own (a sessions rig).
fn spawn_fake_session(sat: &Sat, tag: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = sat.tmp.path().join(format!("fake-{tag}"));
    std::fs::create_dir_all(fake_dir.join("fixtures")).unwrap();
    let wrapper = fake_dir.join("claude");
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

/// A message typed into `tag`'s session on `sat`.
fn say(sat: &Sat, tag: &str, text: &str) {
    sat.session_mgr
        .lock()
        .unwrap()
        .send_user_message(tag, text, &[])
        .expect("the message is accepted");
}

fn is_turn_completed(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::TurnCompleted { .. },
            ..
        }
    )
}

/// A local client on `sat`, attached to `tag`'s transcript.
async fn local_attach(sat: &Sat, tag: &str) -> Conn {
    let mut c = Rig::unix_at(&sat.socket, vec![]).await;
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

/// The session behind `driver` replays `lines` (one turn) and the turn ends.
async fn replay(sat: &Sat, driver: &mut Conn, tag: &str, name: &str, lines: &[Value]) {
    let path = sat.tmp.path().join(format!("{name}.jsonl"));
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, body).unwrap();
    driver
        .send(&ClientMsg::SessionSend {
            tag: tag.into(),
            text: format!("TRANSCRIPT:{}", path.display()),
            images: Vec::new(),
            client_ref: None,
        })
        .await;
    driver
        .next_matching("the replayed turn to end", is_turn_completed)
        .await;
}

// ── devices ───────────────────────────────────────────────────────────────────

/// A paired device and its connection.
struct Dev {
    id: String,
    token: String,
    conn: Conn,
}

impl Dev {
    /// A paired iPhone on the lowest tier (the View tier: Act's `Watch`).
    async fn phone(primary: &Rig, name: &str) -> Dev {
        let minted = primary.mint_device(name);
        let mut conn = primary.device(&minted.token, &[], vec![]).await;
        let first = conn
            .next_matching("the first Act state", |m| {
                matches!(m, ServerMsg::DeviceActState { .. })
            })
            .await;
        match first {
            ServerMsg::DeviceActState { tier, .. } => {
                assert_eq!(tier, ActTier::Watch, "a new iPhone reads on the View tier")
            }
            _ => unreachable!(),
        }
        Dev {
            id: minted.device_id,
            token: minted.token,
            conn,
        }
    }

    /// A paired device of `kind`, connected over the WebSocket as a phone is.
    async fn of_kind(primary: &Rig, name: &str, kind: DeviceKind) -> Dev {
        let r = primary
            .registry
            .redeem(name, kind, None, None)
            .expect("a device record");
        let conn = primary.device(&r.token, &[], vec![]).await;
        Dev {
            id: r.device_id,
            token: r.token,
            conn,
        }
    }
}

/// The phone's routed attach to `tag` on `host` (the focus list first, as the
/// app does).
async fn attach_routed(c: &mut Conn, host: &str, tag: &str) {
    c.send(&ClientMsg::FocusList {
        host: Some(host.into()),
    })
    .await;
    c.next_matching("the focus list", |m| {
        matches!(m, ServerMsg::FocusListResp { .. })
    })
    .await;
    c.send(&ClientMsg::SessionAttach {
        tag: tag.into(),
        host: Some(host.into()),
        approval_cards: false,
    })
    .await;
    c.next_matching("the transcript snapshot", |m| {
        matches!(m, ServerMsg::SessionTurns { .. })
    })
    .await;
}

// ── Show ──────────────────────────────────────────────────────────────────────

/// `"s_"` + 22 base64url characters: 128 random bits.
fn new_show_id() -> String {
    format!(
        "s_{}",
        URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes())
    )
}

fn visual_show(host: Option<&str>, tag: &str, visual_id: &str, show_id: &str) -> ClientMsg {
    ClientMsg::VisualShow {
        host: host.map(str::to_string),
        tag: tag.into(),
        visual_id: visual_id.into(),
        show_id: show_id.into(),
    }
}

/// A tap: send a Show under a new `show_id`; the id.
async fn tap(conn: &mut Conn, host: Option<&str>, tag: &str, visual_id: &str) -> String {
    let show_id = new_show_id();
    conn.send(&visual_show(host, tag, visual_id, &show_id))
        .await;
    show_id
}

fn is_answer_to(m: &ServerMsg, id: &str) -> bool {
    matches!(
        m,
        ServerMsg::VisualData { show_id, .. } | ServerMsg::VisualUnavailable { show_id, .. }
            if show_id == id
    )
}

/// The one answer to `show_id` (a picture or the reason there is none).
async fn answer_to(conn: &mut Conn, show_id: &str) -> ServerMsg {
    let id = show_id.to_string();
    conn.next_matching("the answer to the Show", move |m| is_answer_to(m, &id))
        .await
}

/// The reason a Show was not answered with a picture; panics on a picture.
fn reason_of(m: &ServerMsg) -> VisualUnavailableReason {
    match m {
        ServerMsg::VisualUnavailable { reason, .. } => *reason,
        other => panic!("expected visual_unavailable, got a different frame: {other:?}"),
    }
}

/// Tap and read the answer's reason.
async fn show_reason(
    conn: &mut Conn,
    host: Option<&str>,
    tag: &str,
    visual_id: &str,
) -> VisualUnavailableReason {
    let id = tap(conn, host, tag, visual_id).await;
    reason_of(&answer_to(conn, &id).await)
}

fn is_visual_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::VisualData { .. } | ServerMsg::VisualUnavailable { .. }
    )
}

fn visual_note(block: &TurnBlock) -> bool {
    matches!(
        block,
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            ..
        }
    )
}

/// Every block of every transcript frame in `frames`, in arrival order
/// (snapshots' turns, `TurnStarted` turns, appended and noted blocks).
fn blocks_in(frames: &[ServerMsg]) -> Vec<TurnBlock> {
    let mut out = Vec::new();
    for m in frames {
        match m {
            ServerMsg::SessionTurns { turns, .. } => {
                out.extend(turns.iter().flat_map(|t| t.blocks.clone()))
            }
            ServerMsg::SessionTurnDelta { delta, .. } => match delta {
                TurnDelta::TurnStarted { turn } => out.extend(turn.blocks.clone()),
                TurnDelta::BlockAppended { block, .. } | TurnDelta::Note { block, .. } => {
                    out.push(block.clone())
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// The turns of a snapshot, if `m` is one.
fn snapshot_turns(m: &ServerMsg) -> Option<&Vec<Turn>> {
    match m {
        ServerMsg::SessionTurns { turns, .. } => Some(turns),
        _ => None,
    }
}

// ── the world: primary, personal satellite with a session, devices ────────────

#[derive(Clone)]
struct Opts {
    share_pictures: bool,
    with_work: bool,
    approvals: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            share_pictures: true,
            with_work: false,
            approvals: false,
        }
    }
}

/// A work satellite with a session and the real tool, as a work Mac has them.
struct Work {
    driver: Conn,
    _sessions: SatelliteSessions,
    sat: Sat,
    tool: McpSharedState,
}

/// Fields drop in this order: the connections, the work satellite, the personal
/// satellite's sessions and the satellite, and last the primary rig, whose
/// exclusive environment lock must outlive them all.
struct World {
    phone: Dev,
    phone2: Dev,
    /// The primary's Mac app, attached to the focus on kobe.
    mac: Conn,
    /// A local client on kobe that types into the session.
    driver: Conn,
    work: Option<Work>,
    _sessions: SatelliteSessions,
    tool: McpSharedState,
    sat: Sat,
    primary: Rig,
    pic: Pic,
    tree: Tree,
    fake: PathBuf,
}

/// What the real tool offered, and what the session then replayed.
struct Offered {
    visual_id: String,
    result: Value,
    /// The delivered bytes, as the store holds them.
    stored: Vec<u8>,
}

impl World {
    async fn new() -> World {
        World::with(Opts::default()).await
    }

    async fn with(o: Opts) -> World {
        let primary = Rig::with_sessions().await;
        let sat = join(
            &primary,
            HOST,
            Egress::Personal,
            &SatOpts {
                share_pictures: o.share_pictures,
                approvals: o.approvals,
                ..SatOpts::default()
            },
        )
        .await;
        let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
        let pic = noise_pic(48, 48);
        let tree = picture_tree(&canary(), &pic);
        let fake = spawn_fake_session(&sat, TAG);
        open_registry(&sat, &[(TAG, &tree.dir.path().to_string_lossy())]);
        let tool = tool_state(&sat);
        let driver = local_attach(&sat, TAG).await;

        let work = if o.with_work {
            let wsat = join(&primary, WORK_HOST, Egress::Work, &SatOpts::default()).await;
            let wsessions = SatelliteSessions(Arc::clone(&wsat.session_mgr));
            spawn_fake_session(&wsat, TAG);
            open_registry(&wsat, &[(TAG, &tree.dir.path().to_string_lossy())]);
            let wtool = tool_state(&wsat);
            let wdriver = local_attach(&wsat, TAG).await;
            Some(Work {
                driver: wdriver,
                _sessions: wsessions,
                sat: wsat,
                tool: wtool,
            })
        } else {
            None
        };

        let mut phone = Dev::phone(&primary, "Rivera iPhone").await;
        let mut phone2 = Dev::phone(&primary, "Rivera iPad mini").await;
        let mut mac = primary.unix(vec![], true).await;
        attach_routed(&mut phone.conn, HOST, TAG).await;
        attach_routed(&mut phone2.conn, HOST, TAG).await;
        attach_routed(&mut mac, HOST, TAG).await;
        World {
            phone,
            phone2,
            mac,
            driver,
            work,
            _sessions: sessions,
            tool,
            sat,
            primary,
            pic,
            tree,
            fake,
        }
    }

    /// The session replays `lines` (one turn) and the turn ends everywhere it is
    /// followed: on the satellite and on every connection attached through the primary.
    async fn replay(&mut self, name: &str, lines: &[Value]) {
        replay(&self.sat, &mut self.driver, TAG, name, lines).await;
        for conn in [&mut self.phone.conn, &mut self.phone2.conn, &mut self.mac] {
            conn.next_matching("the turn to end on the connection", is_turn_completed)
                .await;
        }
    }

    /// The arguments of a tool call about the world's picture.
    fn args(&self) -> Value {
        json!({
            "path": self.tree.file.to_string_lossy(),
            "title": "Icon candidates, sheet 2 of 3",
            "description": "Twelve app icon variants on dark and light backgrounds",
        })
    }

    /// Call the real tool, then have the session replay the call and its
    /// result, as the CLI would write them; wait until the turn ended.
    async fn offer(&mut self) -> Offered {
        let resp = show_picture(&self.tool, &self.args(), Some(TAG)).await;
        assert_eq!(
            resp["ok"],
            json!(true),
            "the tool offered the picture: {resp}"
        );
        let visual_id = resp["visual_id"].as_str().unwrap().to_string();
        let (_, stored) = self.sat.store.get(&visual_id).expect("the picture is held");
        let lines = offer_lines("toolu_pic1", &self.tree.file, &resp);
        self.replay("offer", &lines).await;
        Offered {
            visual_id,
            result: resp,
            stored,
        }
    }

    /// Store a picture directly (not through the tool) and replay the call and
    /// the result the tool would have given. For scenarios that are not about
    /// the tool.
    async fn offer_stored(&mut self, name: &str) -> Offered {
        let meta = offer_direct(&self.sat.store, TAG, 1, &self.pic);
        let result = tool_success(&meta, Some("Icon candidates"), "Twelve app icon variants");
        let lines = offer_lines("toolu_pic1", &self.tree.file, &result);
        self.replay(name, &lines).await;
        Offered {
            visual_id: meta.visual_id,
            result,
            stored: self.pic.bytes.clone(),
        }
    }

    fn needles(&self, offered: &Offered) -> Needles {
        Needles::new(&self.tree.canary, &offered.stored)
    }
}

// ── a hand-written satellite socket on the primary ────────────────────────────

/// A WebSocket the primary admits as a satellite, driven by the test: it can
/// send any uplink frame and keeps every frame the primary writes to it.
struct RawSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    inbox: Vec<Value>,
    seen: Vec<Value>,
    host: String,
}

impl RawSat {
    async fn connect(primary: &Rig, name: &str, egress: Egress) -> RawSat {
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
            inbox: vec![],
            seen: vec![],
            host: name.to_string(),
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

    /// Publish a focus registry naming `tags`, and wait until the primary has it.
    async fn publish_focuses(&mut self, primary: &Rig, tags: &[&str]) {
        // As a host publishes them: no folder (it is not for the network).
        let focuses = tags
            .iter()
            .map(|t| {
                serde_json::from_value(json!({
                    "tag": t, "display_name": "x", "agent_name": "cody", "is_built_in": false,
                }))
                .unwrap()
            })
            .collect();
        self.send(&UplinkFrame::Publish {
            msg: ServerMsg::FocusRegistryUpdated {
                focuses,
                host: Some(self.host.clone()),
            },
        })
        .await;
        let host = self.host.clone();
        Rig::wait_until("the primary to have the host's registry", || {
            primary.hub.router().has_published(&host)
        })
        .await;
    }

    /// The next routed `visual_show`: its request id and the request's `msg`.
    async fn next_show(&mut self) -> (String, Value) {
        let f = self
            .next("a routed visual_show", |f| {
                f["uplink"] == "request" && f["msg"]["type"] == "visual_show"
            })
            .await;
        (f["id"].as_str().unwrap().to_string(), f["msg"].clone())
    }

    /// A verb the primary answers under its own request id, then a short quiet
    /// read: afterwards `seen` holds whatever the primary had queued for this
    /// socket before the answer.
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

    /// How many `visual_show` requests the primary ever sent this socket.
    fn shows_seen(&self) -> usize {
        self.seen
            .iter()
            .filter(|f| f["uplink"] == "request" && f["msg"]["type"] == "visual_show")
            .count()
    }

    async fn reply(&mut self, id: &str, msg: ServerMsg) {
        self.send(&UplinkFrame::Reply {
            id: id.to_string(),
            msg,
        })
        .await;
    }
}

/// A primary, a hand-written satellite "kobe" that publishes `TAG`, and two
/// paired iPhones.
struct RawWorld {
    phone: Dev,
    phone2: Dev,
    sat: RawSat,
    primary: Rig,
}

impl RawWorld {
    async fn new() -> RawWorld {
        RawWorld::with_egress(Egress::Personal).await
    }

    async fn with_egress(egress: Egress) -> RawWorld {
        let primary = Rig::new().await;
        let mut sat = RawSat::connect(&primary, HOST, egress).await;
        // A work host publishes no focus the primary would list by tag.
        if egress == Egress::Personal {
            sat.publish_focuses(&primary, &[TAG]).await;
        }
        let phone = Dev::phone(&primary, "Rivera iPhone").await;
        let phone2 = Dev::phone(&primary, "Rivera iPad mini").await;
        RawWorld {
            phone,
            phone2,
            sat,
            primary,
        }
    }

    /// The phone taps; the host receives the request. (Show id, request id.)
    async fn tapped(&mut self, visual_id: &str) -> (String, String) {
        let show_id = tap(&mut self.phone.conn, Some(HOST), TAG, visual_id).await;
        let (id, msg) = self.sat.next_show().await;
        assert_eq!(
            msg["show_id"],
            json!(show_id),
            "the host is asked for this tap"
        );
        assert_eq!(msg["visual_id"], json!(visual_id));
        assert_eq!(msg["tag"], json!(TAG));
        assert!(
            msg.get("host").is_none(),
            "the request names no host: {msg}"
        );
        (show_id, id)
    }
}

/// A well-formed `visual_data` for a Show, from `png` (what an honest host sends).
fn data_frame(show_id: &str, visual_id: &str, png: &[u8], width: u32, height: u32) -> ServerMsg {
    ServerMsg::VisualData {
        host: Some(HOST.into()),
        tag: TAG.into(),
        visual_id: visual_id.into(),
        show_id: show_id.into(),
        media_type: nostromo::ipc::act::images::ImageMediaType::Png,
        width,
        height,
        data: STANDARD.encode(png),
    }
}

// ── a hand-written primary, for the C1 flag ───────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Reception {
    /// Upgrade, read the `Hello`, answer a `Welcome`.
    Welcome,
    /// Take the TCP connection and drop it.
    Refuse,
}

struct FakePrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    features: Arc<Mutex<Vec<String>>>,
    reception: Arc<Mutex<Reception>>,
    kick: tokio::sync::mpsc::UnboundedSender<()>,
}

async fn fake_primary(features: &[&str]) -> FakePrimary {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let features = Arc::new(Mutex::new(
        features.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
    ));
    let reception = Arc::new(Mutex::new(Reception::Welcome));
    let (kick, mut kicked) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (f2, feat2, rec2) = (
        Arc::clone(&frames),
        Arc::clone(&features),
        Arc::clone(&reception),
    );
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            if *rec2.lock().unwrap() == Reception::Refuse {
                drop(sock);
                continue;
            }
            let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
                continue;
            };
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
                                let welcome = json!({"uplink": "server", "msg": {
                                    "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                                    "daemon_pid": 1, "features": *feat2.lock().unwrap(),
                                }});
                                ws.send(Message::Text(welcome.to_string())).await.unwrap();
                            }
                        }
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                    Some(()) = kicked.recv() => {
                        let _ = ws.close(None).await;
                        break;
                    }
                }
            }
        }
    });
    FakePrimary {
        port,
        frames,
        features,
        reception,
        kick,
    }
}

impl FakePrimary {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    fn subscribes(&self) -> usize {
        self.frames()
            .iter()
            .filter(|f| f["msg"]["type"] == "subscribe")
            .count()
    }

    /// Drop the satellite's socket now.
    fn kick(&self) {
        let _ = self.kick.send(());
    }

    fn set_features(&self, features: &[&str]) {
        *self.features.lock().unwrap() = features.iter().map(|f| f.to_string()).collect();
    }

    fn set_reception(&self, r: Reception) {
        *self.reception.lock().unwrap() = r;
    }
}
