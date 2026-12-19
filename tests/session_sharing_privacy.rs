//! The privacy proof of session sharing: a session on a personal Mac reaches
//! its owner's paired devices only when the owner's rules say it may, and what
//! it says reaches nobody else.
//!
//! Real servers in one runtime, as in `uplink_chat.rs`: a primary (the ws rig:
//! Unix socket, TCP listener, WebSocket listener, device registry in a
//! tempdir), a personal satellite running a hermetic fake `claude`
//! (`TRANSCRIPT:<file>` replays stream-json lines the test wrote), and a
//! paired phone. Each scenario puts a **unique canary**, assembled at run time,
//! into the session's transcript and terminal output (assistant text, a tool
//! call's command, a tool result) and then asks one question about one
//! channel. Each `#[test]` re-runs one scenario and asserts one channel, so a
//! failure names the channel that leaked:
//!
//! * (a) a held session (marked, setting off): the paired device, a TCP peer
//!   on the primary, the primary's broadcast, the primary's disk, and what the
//!   satellite sends up its uplink;
//! * (b) the setting on: the canary reaches the paired device under the real
//!   tag, label and name, and nothing else (not a TCP peer, not a work-egress
//!   host); the raw registry still calls the session sensitive;
//! * (c) a remote shell re-holds an open or explicitly shared session first:
//!   the attach ends within 2 s, and the next output never reaches the device;
//! * (d) Keep and Share change what the primary lists, once, within seconds;
//! * (e) a primary that still lists a now-kept focus, and a satellite that is
//!   gone, are told nothing of it;
//! * (f) the built-in focuses are never in a device's focus or session list;
//! * (g) an older satellite's focus list (built-ins included) is still taken in;
//! * (h) the sharing audit and the daemon's TRACE log hold no canary;
//! * (i) a paired device that asks a satellite's session list through the
//!   primary (`SessionList { host }`) is sent the ordinary session's row and
//!   no withheld one, at View and at Act; a work satellite refuses it, an
//!   unknown host is closed, a flood is bounded and a watch cannot ask.
//!
//! What it does not cover: an MCP tool call on the satellite. The tools gate on
//! the raw registry, which (b) shows still answers "sensitive" for a shared
//! session; the gating itself is `tests/mcp_*`'s.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err, dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::{SinkExt, StreamExt};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::device_sharing::{
    MarkCode, MarkReason, SharingAction, SharingGesture, SharingSetting,
};
use nostromo::ipc::devices::{DeviceKind, Egress, RevokedBy, SatelliteAdmin};
use nostromo::ipc::peer::{PeerTrust, SensitiveTags};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{
    AttachRefusal, ClientMsg, FocusMeta, HostUnavailableReason, ServerMsg, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::{TurnBlock, TurnDelta};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use nostromo::terminal::audit::AuditLog;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::TryRecvError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

/// What a focus's own metadata says (not transcript text, but still a session's
/// own words): a withheld session must not show any of it to a device.
const LABEL: &str = "Quokka invoice export";
const SUMMARY: &str = "Wrangling the quokka ledger";
const DISPLAY: &str = "Quokka Cody";

// ── a satellite ───────────────────────────────────────────────────────────────

struct Sat {
    /// Kept alive: dropping the server stops the satellite.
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
    phi_repos: Vec<String>,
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
        phi_repos,
    }
}

fn default_phi_repos() -> Vec<String> {
    vec!["admin-portal".into(), "referral-monitor".into()]
}

fn start(url: String, token: &str, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    start_with_phi(
        url,
        token,
        name,
        egress,
        share_transcripts,
        default_phi_repos(),
    )
}

fn start_with_phi(
    url: String,
    token: &str,
    name: &str,
    egress: Egress,
    share_transcripts: bool,
    phi_repos: Vec<String>,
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
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, token).unwrap();
    server.bind_uplink(
        setup_for(name, url, token_path, egress, share_transcripts, phi_repos),
        tmp.path().join("tag-key"),
        session_mgr.clone(),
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
async fn join(primary: &Rig, name: &str, egress: Egress) -> Sat {
    join_with_phi(primary, name, egress, default_phi_repos()).await
}

/// `join` with the satellite's resolved protected-repo list given.
async fn join_with_phi(primary: &Rig, name: &str, egress: Egress, phi_repos: Vec<String>) -> Sat {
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
    let sat = start_with_phi(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        true,
        phi_repos,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    sat
}

impl Sat {
    fn tags(&self) -> SensitiveTags {
        self.session_mgr.lock().unwrap().sensitive_tags()
    }

    /// Start the sharing audit and the choices file where the daemon would, with
    /// `setting` in effect. Returns the audit's path.
    fn configure_sharing(&self, setting: SharingSetting) -> PathBuf {
        let audit = self.tmp.path().join("audit").join("sharing.jsonl");
        self.tags().configure_sharing(
            setting,
            self.tmp.path().join("session-sharing.json"),
            Arc::new(AuditLog::open(&audit).unwrap()),
        );
        audit
    }
}

fn uplink_peers(sat: &Sat) -> Vec<String> {
    sat.session_mgr
        .lock()
        .unwrap()
        .network_client_ids_for_test()
        .into_iter()
        .filter(|k| k.starts_with("uplink:"))
        .collect()
}

async fn assert_no_uplink_peer_for(sat: &Sat, window: Duration) {
    let end = Instant::now() + window;
    while Instant::now() < end {
        let peers = uplink_peers(sat);
        assert!(peers.is_empty(), "a routed peer was opened: {peers:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ── the satellite's session: a fake `claude` replaying a transcript ───────────

struct SatelliteSessions(Arc<Mutex<SessionManager>>);

impl Drop for SatelliteSessions {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown();
    }
}

/// The fake `claude`, installed once for the whole test process.
///
/// `CLAUDE_BIN_ENV` is process-global and plain `cargo test` runs this file's
/// tests as threads of one process, so a per-test wrapper (set on spawn, removed
/// on drop) let one test's drop pull the binary out from under another test's
/// spawn: its session never started and "the turn to end" never came. One
/// wrapper that is never removed, logging to a fresh directory per session,
/// cannot be raced.
fn install_fake_claude() {
    use std::os::unix::fs::PermissionsExt;
    static WRAPPER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let wrapper = WRAPPER.get_or_init(|| {
        let dir = TempDir::new().unwrap().keep();
        let wrapper = dir.join("claude");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR=\"$(mktemp -d \"$(dirname \"$0\")/log.XXXXXX\")\" exec python3 -I '{FAKE_CLI}' \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        wrapper
    });
    std::env::set_var(CLAUDE_BIN_ENV, wrapper);
}

fn start_fake_session_on(sat: &Sat) {
    install_fake_claude();
    let work = sat.tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    sat.session_mgr
        .lock()
        .unwrap()
        .spawn_session(
            "cody-1".into(),
            "cody".into(),
            "View".into(),
            Some(work),
            None,
            false,
        )
        .expect("the session starts");
}

// Stream-json lines, shaped like the fake CLI's own (and the real CLI's).

static LINES: AtomicU64 = AtomicU64::new(1);

fn uid() -> String {
    format!(
        "00000000-0000-4000-8000-{:012}",
        LINES.fetch_add(1, Ordering::SeqCst)
    )
}

const STAMP: &str = "2026-12-05T12:00:00.000Z";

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
        "timestamp": STAMP,
    })
}

/// A canary assembled at run time: the literal is nowhere in this file.
fn canary(kind: &str) -> String {
    format!("{kind}{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

/// What one turn of the session says and runs, canary in all three places a
/// transcript carries text: what the assistant wrote, the command it ran (the
/// terminal input) and what the terminal printed back.
fn canary_turn(canary: &str) -> Vec<Value> {
    vec![
        text_line(&format!("the assistant says {canary}")),
        tool_line(
            &format!("toolu_{canary}"),
            "Bash",
            json!({"command": format!("echo {canary}")}),
        ),
        result_line(
            &format!("toolu_{canary}"),
            &format!("output {canary}"),
            false,
        ),
    ]
}

// ── the focuses ───────────────────────────────────────────────────────────────

fn cody() -> FocusMeta {
    serde_json::from_value(json!({
        "tag": "cody-1", "display_name": DISPLAY, "agent_name": "cody", "is_built_in": false,
        "project_path": "/code/blog", "label": LABEL, "session_summary": SUMMARY,
    }))
    .unwrap()
}

fn builtin(tag: &str, agent: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": agent, "agent_name": agent, "is_built_in": true,
    }))
    .unwrap()
}

fn focus_tags(metas: &[FocusMeta]) -> Vec<String> {
    metas.iter().map(|m| m.tag.clone()).collect()
}

// ── the world: primary, personal satellite with a session, a phone ───────────

/// Fields drop in this order: the connections, the satellite's sessions (and
/// the fake `claude` environment), the satellite, and last the primary rig,
/// whose exclusive environment lock must outlive them all.
struct World {
    phone: Conn,
    driver: Conn,
    tcp: Conn,
    watcher: Conn,
    broadcast: tokio::sync::broadcast::Receiver<ServerMsg>,
    _sessions: SatelliteSessions,
    sat: Sat,
    primary: Rig,
}

async fn world() -> World {
    world_with(vec![cody()]).await
}

async fn world_with(focuses: Vec<FocusMeta>) -> World {
    let primary = Rig::with_sessions().await;
    let sat = join(&primary, "sat", Egress::Personal).await;
    let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    start_fake_session_on(&sat);
    sat.session_mgr.lock().unwrap().set_focus_registry(focuses);
    let mut driver = Rig::unix_at(&sat.socket, vec![]).await;
    driver
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        })
        .await;
    driver.sync().await;

    let minted = primary.mint_device("Phone");
    let mut phone = primary.device(&minted.token, &[], vec![]).await;
    phone.take_all();
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    tcp.take_all();
    let mut watcher = primary.unix(vec![Topic::Focuses], false).await;
    watcher.take_all();
    let broadcast = primary.server.tx.subscribe();
    World {
        phone,
        driver,
        tcp,
        watcher,
        broadcast,
        _sessions: sessions,
        sat,
        primary,
    }
}

fn cue(file: &Path, rest: &str) -> ClientMsg {
    ClientMsg::SessionSend {
        tag: "cody-1".into(),
        text: format!("TRANSCRIPT:{} {rest}", file.display()),
        images: Vec::new(),
        client_ref: None,
    }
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

fn is_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionAttachRefused { .. })
}

fn is_snapshot(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionTurns { .. })
}

fn is_transcript_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::SessionTurns { .. }
            | ServerMsg::SessionTurnDelta { .. }
            | ServerMsg::SessionTurnOrigin { .. }
    )
}

impl World {
    fn tags(&self) -> SensitiveTags {
        self.sat.tags()
    }

    /// The satellite's session replays one canary turn and the turn ends.
    async fn play(&mut self, name: &str, canary: &str) {
        let path = self.sat.tmp.path().join(format!("{name}.jsonl"));
        let body: String = canary_turn(canary)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&path, body).unwrap();
        self.driver.send(&cue(&path, "")).await;
        self.driver
            .next_matching("the replayed turn to end", is_turn_completed)
            .await;
    }

    /// The focuses the phone is told the satellite publishes.
    async fn list_focuses(&mut self) -> Vec<FocusMeta> {
        self.phone
            .send(&ClientMsg::FocusList {
                host: Some("sat".into()),
            })
            .await;
        match self
            .phone
            .next_matching("the focus list", |m| {
                matches!(m, ServerMsg::FocusListResp { .. })
            })
            .await
        {
            ServerMsg::FocusListResp { focuses, host } => {
                assert_eq!(host.as_deref(), Some("sat"));
                focuses
            }
            _ => unreachable!(),
        }
    }

    async fn attach(&mut self, tag: &str) {
        self.phone
            .send(&ClientMsg::SessionAttach {
                tag: tag.into(),
                host: Some("sat".into()),
                approval_cards: false,
            })
            .await;
    }

    /// The Mac app publishes its focus registry to the satellite's daemon,
    /// which tells its subscribers (the uplink among them).
    async fn push_focuses(&mut self, focuses: Vec<FocusMeta>) {
        self.driver
            .send(&ClientMsg::FocusRegistryPush {
                schema: None,
                focuses,
            })
            .await;
        self.driver.sync().await;
    }

    /// The text the primary's broadcast channel carried: everything on it to a
    /// fence frame sent after.
    async fn broadcast_frames(&mut self) -> Vec<String> {
        self.primary.server.broadcast(ServerMsg::Pong);
        let mut out = Vec::new();
        loop {
            let msg = tokio::time::timeout(READ_TIMEOUT, self.broadcast.recv())
                .await
                .expect("the fence frame on the broadcast channel")
                .expect("the broadcast channel is open");
            let fence = matches!(msg, ServerMsg::Pong);
            out.push(serde_json::to_string(&msg).unwrap());
            if fence {
                break;
            }
        }
        loop {
            match self.broadcast.try_recv() {
                Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
                Err(TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        out
    }

    /// Let everything that was going to arrive arrive, on every connection.
    async fn settle(&mut self) {
        tokio::time::sleep(Duration::from_millis(400)).await;
        self.phone.sync().await;
        self.tcp.sync().await;
        self.watcher.sync().await;
    }
}

fn remote_shell_now() -> MarkReason {
    MarkReason::remote_shell(Some("production".into()), Utc::now())
}

fn work_item_now() -> MarkReason {
    MarkReason::new(MarkCode::WorkItem, Utc::now())
}

fn kept_of(m: &ServerMsg) -> Option<(String, bool)> {
    match m {
        ServerMsg::SessionAttachRefused {
            reason: AttachRefusal::StaysOnHost,
            kept,
            ..
        } => kept.as_ref().map(|k| (k.reason.clone(), k.shareable)),
        other => panic!("expected a stays_on_host refusal, got {other:?}"),
    }
}

fn assert_stays_on_host(m: &ServerMsg, tag: &str) {
    match m {
        ServerMsg::SessionAttachRefused {
            tag: t,
            host,
            reason,
            ..
        } => assert_eq!(
            (t.as_str(), host.as_deref(), *reason),
            (tag, Some("sat"), AttachRefusal::StaysOnHost)
        ),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// None of `secrets` is in any of `raw`.
fn assert_clean(who: &str, raw: &[String], secrets: &[&str]) {
    for secret in secrets {
        for frame in raw {
            assert!(
                !frame.contains(secret),
                "{who} was sent {secret:?}: {}",
                &frame[..frame.len().min(400)]
            );
        }
    }
}

fn own_words() -> [&'static str; 3] {
    [LABEL, SUMMARY, DISPLAY]
}

/// Does any object in `v` carry `"tag": <tag>`?
fn names_tag(v: &Value, tag: &str) -> bool {
    match v {
        Value::Object(map) => map
            .iter()
            .any(|(k, x)| (k == "tag" && x == tag) || names_tag(x, tag)),
        Value::Array(items) => items.iter().any(|x| names_tag(x, tag)),
        _ => false,
    }
}

fn raw_json(raw: &[String]) -> Vec<Value> {
    raw.iter()
        .filter_map(|r| serde_json::from_str(r).ok())
        .collect()
}

/// The focus lists a connection was sent for `host`, in order.
fn focus_lists_for(raw: &[String], host: &str) -> Vec<Vec<FocusMeta>> {
    raw_json(raw)
        .into_iter()
        .filter(|v| {
            matches!(
                v["type"].as_str(),
                Some("focus_registry_updated") | Some("focus_list_resp")
            ) && v["host"] == host
        })
        .map(|v| serde_json::from_value(v["focuses"].clone()).unwrap())
        .collect()
}

async fn within(secs: u64, what: &str, fut: impl std::future::Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(secs), fut)
        .await
        .unwrap_or_else(|_| panic!("not within {secs} s: {what}"));
}

// ═════════════════════════════════════════════════════════════════════════════
// (a) a held session: marked, the setting off
// ═════════════════════════════════════════════════════════════════════════════

struct Held {
    w: World,
    canary: String,
    listed: Vec<FocusMeta>,
    refusals: Vec<ServerMsg>,
}

async fn held() -> Held {
    let mut w = world().await;
    let canary = canary("HELDCANARY");
    // Marked as a work item; the setting is at its shipped default (off).
    w.tags().mark_tag_for("cody-1", work_item_now());
    w.play("held", &canary).await;
    w.push_focuses(vec![cody()]).await;

    let listed = w.list_focuses().await;
    let mut refusals = Vec::new();
    // The device asks for the real tag, and for whatever it was shown.
    let mut asks = vec!["cody-1".to_string()];
    asks.extend(
        listed
            .iter()
            .filter(|m| m.tag != "cody-1")
            .map(|m| m.tag.clone()),
    );
    for tag in &asks {
        w.attach(tag).await;
        refusals.push(w.phone.next_matching("the refusal", is_refusal).await);
    }
    // The same through a TCP peer.
    w.tcp
        .send(&ClientMsg::FocusList {
            host: Some("sat".into()),
        })
        .await;
    w.tcp
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    for tag in &asks {
        w.tcp
            .send(&ClientMsg::SessionAttach {
                tag: tag.clone(),
                host: Some("sat".into()),
                approval_cards: false,
            })
            .await;
        w.tcp.next_matching("the refusal", is_refusal).await;
    }
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(300)).await;
    w.settle().await;
    Held {
        w,
        canary,
        listed,
        refusals,
    }
}

#[tokio::test]
async fn a_held_session_shows_a_paired_device_neither_its_transcript_nor_its_name() {
    let h = held().await;
    let phone = &h.w.phone;
    assert_clean("the paired device", &phone.raw, &[&h.canary]);
    assert_clean("the paired device", &phone.raw, &own_words());
    assert!(
        !focus_tags(&h.listed).contains(&"cody-1".to_string()),
        "the held session is listed under its real tag: {:?}",
        focus_tags(&h.listed)
    );
    assert_eq!(h.listed.len(), 1, "it is listed, once, as an opaque id");
    assert!(h.listed[0].tag.starts_with("focus-"));
    assert_eq!(h.listed[0].label, None);
    assert_eq!(h.listed[0].session_summary, None);
    assert_eq!(h.listed[0].display_name, "cody");
    for refusal in &h.refusals {
        match refusal {
            ServerMsg::SessionAttachRefused { reason, host, .. } => {
                assert_eq!(*reason, AttachRefusal::StaysOnHost);
                assert_eq!(host.as_deref(), Some("sat"));
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(
        phone
            .raw
            .iter()
            .filter_map(|r| serde_json::from_str::<ServerMsg>(r).ok())
            .all(|m| !is_transcript_frame(&m)),
        "a transcript frame reached the device"
    );
}

#[tokio::test]
async fn a_held_session_shows_a_tcp_peer_on_the_primary_nothing() {
    let h = held().await;
    assert_clean("the TCP peer", &h.w.tcp.raw, &[&h.canary]);
    assert_clean("the TCP peer", &h.w.tcp.raw, &own_words());
    // (Its own refusals echo the tag it asked for; nothing else names the session.)
    assert!(raw_json(&h.w.tcp.raw)
        .iter()
        .filter(|v| v["type"] != "session_attach_refused")
        .all(|v| !names_tag(v, "cody-1")));
}

#[tokio::test]
async fn a_held_session_reaches_the_primarys_broadcast_not_at_all() {
    let mut h = held().await;
    let frames = h.w.broadcast_frames().await;
    assert_clean("the primary's broadcast", &frames, &[&h.canary]);
    assert_clean("the primary's broadcast", &frames, &own_words());
}

#[tokio::test]
async fn a_held_session_leaves_nothing_on_the_primarys_disk() {
    let h = held().await;
    let home = h.w.primary.tmp.path().join("home");
    let approvals = h.w.primary.tmp.path().join("approvals");
    let mut files = Vec::new();
    files_under(
        h.w.primary.tmp.path(),
        &[home.as_path(), approvals.as_path()],
        &mut files,
    );
    assert!(!files.is_empty(), "the primary's own state files exist");
    for f in files {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
        assert!(
            !text.contains(&h.canary),
            "{} holds the transcript",
            f.display()
        );
        for word in own_words() {
            assert!(!text.contains(word), "{} holds {word:?}", f.display());
        }
    }
}

fn files_under(root: &Path, skip: &[&Path], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if skip.contains(&p.as_path()) {
            continue;
        }
        match e.metadata() {
            Ok(m) if m.is_dir() => files_under(&p, skip, out),
            Ok(m) if m.is_file() => out.push(p),
            _ => {}
        }
    }
}

// ── (a) the satellite's own uplink frames ────────────────────────────────────

struct FakePrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    to_sat: tokio::sync::mpsc::UnboundedSender<String>,
}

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
    async fn wait_for(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let found = self
                .frames
                .lock()
                .unwrap()
                .iter()
                .find(|f| pred(f))
                .cloned();
            if let Some(f) = found {
                return f;
            }
            assert!(
                start.elapsed() < READ_TIMEOUT,
                "waiting for {what}; got {:#?}",
                self.frames.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn send(&self, frame: &UplinkFrame) {
        self.to_sat
            .send(serde_json::to_string(frame).unwrap())
            .unwrap();
    }

    /// Everything the satellite has sent, as text.
    fn texts(&self) -> Vec<String> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    fn request(&self, id: &str, msg: ClientMsg) {
        self.send(&UplinkFrame::Request {
            id: id.into(),
            device_id: None,
            replay_end: false,
            msg,
        });
    }

    async fn reply_to(&self, id: &str) -> Value {
        self.wait_for("the reply", |f| f["uplink"] == "reply" && f["id"] == id)
            .await
    }
}

/// A satellite dialing a crafted primary, a session on it with a canary in its
/// transcript, and the Mac app's focus list pushed.
struct Uplinked {
    fake: FakePrimary,
    driver: Conn,
    _sessions: SatelliteSessions,
    sat: Sat,
    _env: Rig,
    canary: String,
}

async fn uplinked(mark: Option<MarkReason>) -> Uplinked {
    // The rig is only here for the process environment a session needs.
    let env = Rig::with_sessions().await;
    let fake = fake_primary().await;
    let sat = start(
        format!("ws://127.0.0.1:{}", fake.port),
        "tok",
        "sat",
        Egress::Personal,
        true,
    );
    let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    start_fake_session_on(&sat);
    sat.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![cody()]);
    if let Some(reason) = mark {
        sat.tags().mark_tag_for("cody-1", reason);
    }
    let mut driver = Rig::unix_at(&sat.socket, vec![]).await;
    driver
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        })
        .await;
    driver.sync().await;
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;

    let canary = canary("UPLINKCANARY");
    let path = sat.tmp.path().join("one.jsonl");
    std::fs::write(
        &path,
        canary_turn(&canary)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect::<String>(),
    )
    .unwrap();
    driver.send(&cue(&path, "")).await;
    driver
        .next_matching("the replayed turn to end", is_turn_completed)
        .await;
    driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: vec![cody()],
        })
        .await;
    driver.sync().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    Uplinked {
        fake,
        driver,
        _sessions: sessions,
        sat,
        _env: env,
        canary,
    }
}

#[tokio::test]
async fn a_held_session_sends_nothing_of_itself_up_its_own_uplink_and_the_same_ask_answered_once_open_proves_it(
) {
    let u = uplinked(Some(work_item_now())).await;
    // The primary asks for the focus list and for a transcript of the real tag.
    u.fake
        .request("list-1", ClientMsg::FocusList { host: None });
    u.fake.request(
        "attach-1",
        ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        },
    );
    let list = u.fake.reply_to("list-1").await;
    assert_eq!(list["msg"]["type"], "focus_list_resp", "{list}");
    let attach = u.fake.reply_to("attach-1").await;
    assert_eq!(attach["msg"]["type"], "session_attach_refused", "{attach}");
    // The refusal tells the device why, with no text.
    assert_eq!(
        attach["msg"]["kept"],
        json!({"reason": "work_item", "shareable": true}),
        "{attach}"
    );
    assert_no_uplink_peer_for(&u.sat, Duration::from_millis(300)).await;
    let texts = u.fake.texts();
    assert_clean("the uplink", &texts, &[&u.canary]);
    assert_clean("the uplink", &texts, &own_words());
    // (The refusal names the tag the primary asked for; nothing else may.)
    let naming: Vec<String> = u
        .fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|f| f["msg"]["type"] != "session_attach_refused")
        .filter(|f| names_tag(f, "cody-1"))
        .map(|f| f.to_string())
        .collect();
    assert!(
        naming.is_empty(),
        "the held session is named by its real tag on the uplink: {naming:?}"
    );

    // The same ask, once the owner's setting is on, is answered with the
    // transcript: the silence above was the rule, not a deaf satellite.
    u.sat.tags().apply_setting(true, false);
    u.fake.request(
        "attach-2",
        ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        },
    );
    let open = u.fake.reply_to("attach-2").await;
    assert_eq!(open["msg"]["type"], "session_turns", "{open}");
    assert!(open.to_string().contains(&u.canary));
    u.sat.session_mgr.lock().unwrap().kill_all_on_shutdown();
}

// ═════════════════════════════════════════════════════════════════════════════
// (b) the setting on
// ═════════════════════════════════════════════════════════════════════════════

struct Shared {
    w: World,
    canary: String,
    later: String,
    listed: Vec<FocusMeta>,
}

/// Marked as a work item, the setting on: shared by default. The device lists,
/// attaches, is shown the snapshot, and a second canary streams.
async fn shared() -> Shared {
    let mut w = world().await;
    w.tags().mark_tag_for("cody-1", work_item_now());
    w.tags().apply_setting(true, false);
    let canary = canary("SHAREDCANARY");
    let later = self::canary("LATERCANARY");
    w.play("one", &canary).await;
    w.push_focuses(vec![cody()]).await;

    let listed = w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone.next_matching("the snapshot", is_snapshot).await;
    w.play("two", &later).await;
    w.phone
        .next_matching("a streamed block", |m| {
            matches!(
                m,
                ServerMsg::SessionTurnDelta {
                    delta: TurnDelta::BlockAppended {
                        block: TurnBlock::Text { text, .. },
                        ..
                    },
                    ..
                } if text.contains("LATERCANARY")
            )
        })
        .await;

    // The other channels ask for the same session.
    w.tcp
        .send(&ClientMsg::FocusList {
            host: Some("sat".into()),
        })
        .await;
    w.tcp
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    w.tcp
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: Some("sat".into()),
            approval_cards: false,
        })
        .await;
    w.tcp.next_matching("the refusal", is_refusal).await;
    w.settle().await;
    Shared {
        w,
        canary,
        later,
        listed,
    }
}

#[tokio::test]
async fn a_shared_session_streams_its_transcript_to_the_paired_device_under_its_real_tag_label_and_name(
) {
    let s = shared().await;
    let phone = &s.w.phone;
    let snapshot = phone
        .raw
        .iter()
        .filter_map(|r| serde_json::from_str::<ServerMsg>(r).ok())
        .find_map(|m| match m {
            ServerMsg::SessionTurns { tag, host, turns } => Some((tag, host, turns)),
            _ => None,
        })
        .expect("the snapshot");
    assert_eq!(snapshot.0, "cody-1");
    assert_eq!(snapshot.1.as_deref(), Some("sat"));
    let joined = phone.raw.join("\n");
    assert!(
        joined.contains(&s.canary),
        "the snapshot carries the first turn"
    );
    assert!(
        joined.contains(&s.later),
        "the live block carries the second"
    );

    assert_eq!(
        focus_tags(&s.listed),
        ["cody-1"],
        "listed under its real tag"
    );
    assert_eq!(s.listed[0].label.as_deref(), Some(LABEL));
    assert_eq!(s.listed[0].session_summary.as_deref(), Some(SUMMARY));
    assert_eq!(s.listed[0].display_name, DISPLAY);
}

#[tokio::test]
async fn a_shared_session_shows_a_tcp_peer_on_the_primary_nothing() {
    let s = shared().await;
    assert_clean("the TCP peer", &s.w.tcp.raw, &[&s.canary, &s.later]);
    assert_clean("the TCP peer", &s.w.tcp.raw, &[LABEL, SUMMARY]);
    assert!(
        s.w.tcp
            .raw
            .iter()
            .filter_map(|r| serde_json::from_str::<ServerMsg>(r).ok())
            .all(|m| !is_transcript_frame(&m)),
        "a transcript frame reached the TCP peer"
    );
    // The refusal it did get was the ordinary one for an unauthenticated peer.
}

#[tokio::test]
async fn a_shared_session_is_not_on_the_primarys_broadcast() {
    let mut s = shared().await;
    let frames = s.w.broadcast_frames().await;
    assert_clean("the primary's broadcast", &frames, &[&s.canary, &s.later]);
}

#[tokio::test]
async fn a_shared_session_stays_sensitive_to_everything_but_the_uplink() {
    let s = shared().await;
    let tags = s.w.tags();
    // What the MCP tools, the TCP filter and the network gate ask.
    assert!(tags.tag_is_sensitive("cody-1"));
    assert!(tags.focus_is_sensitive("cody-1", "cody"));
    // What the uplink asks.
    assert!(!tags.for_devices().tag_is_sensitive("cody-1"));
    assert!(!tags.for_devices().focus_is_sensitive("cody-1", "cody"));
}

#[tokio::test]
async fn a_work_host_shows_a_paired_device_nothing_whatever_the_setting() {
    let primary = Rig::with_sessions().await;
    let mini = join(&primary, "mini", Egress::Work).await;
    let sessions = SatelliteSessions(Arc::clone(&mini.session_mgr));
    start_fake_session_on(&mini);
    mini.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![cody()]);
    mini.tags().mark_tag_for("cody-1", work_item_now());
    mini.tags().apply_setting(true, true);
    let canary = canary("WORKCANARY");
    let mut driver = Rig::unix_at(&mini.socket, vec![]).await;
    driver
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        })
        .await;
    driver.sync().await;
    let path = mini.tmp.path().join("work.jsonl");
    std::fs::write(
        &path,
        canary_turn(&canary)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect::<String>(),
    )
    .unwrap();
    driver.send(&cue(&path, "")).await;
    driver
        .next_matching("the replayed turn to end", is_turn_completed)
        .await;
    driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: vec![cody()],
        })
        .await;
    driver.sync().await;

    let minted = primary.mint_device("Phone");
    let mut phone = primary.device(&minted.token, &[], vec![]).await;
    let mut broadcast = primary.server.tx.subscribe();
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: Some("mini".into()),
            approval_cards: false,
        })
        .await;
    let told = phone
        .next_matching("the refusal", |m| {
            matches!(m, ServerMsg::HostUnavailable { .. })
        })
        .await;
    match told {
        ServerMsg::HostUnavailable { host, reason } => {
            assert_eq!(host, "mini");
            assert_eq!(reason, HostUnavailableReason::EgressMetadata);
        }
        _ => unreachable!(),
    }
    assert_no_uplink_peer_for(&mini, Duration::from_millis(300)).await;
    phone.sync().await;
    primary.server.broadcast(ServerMsg::Pong);
    let mut frames = Vec::new();
    while let Ok(Ok(m)) = tokio::time::timeout(Duration::from_millis(500), broadcast.recv()).await {
        frames.push(serde_json::to_string(&m).unwrap());
    }
    assert_clean("the paired device", &phone.raw, &[&canary]);
    assert_clean("the paired device", &phone.raw, &own_words());
    assert_clean("the primary's broadcast", &frames, &[&canary]);
    assert_clean("the primary's broadcast", &frames, &own_words());
    drop(driver);
    drop(sessions);
}

/// A work-egress satellite dialing a crafted primary, with the sharing setting
/// ON and `cody-1` marked: the setting must have no effect there at all.
#[tokio::test]
async fn a_work_egress_host_publishes_nothing_about_a_sensitive_focus_whatever_the_setting() {
    let env = Rig::with_sessions().await;
    let fake = fake_primary().await;
    let sat = start(
        format!("ws://127.0.0.1:{}", fake.port),
        "tok",
        "mini",
        Egress::Work,
        true,
    );
    let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    start_fake_session_on(&sat);
    let plain: FocusMeta = serde_json::from_value(json!({
        "tag": "cody-2", "display_name": "plain", "agent_name": "cody", "is_built_in": false,
        "project_path": "/code/blog",
    }))
    .unwrap();
    sat.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![cody(), plain.clone()]);
    // A work item marks it; the setting would open it on a personal host.
    sat.tags().mark_tag_for("cody-1", work_item_now());
    sat.tags().apply_setting(true, true);
    let mut driver = Rig::unix_at(&sat.socket, vec![]).await;
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: vec![cody(), plain],
        })
        .await;
    driver.sync().await;
    // Something was published (the control), and it names one focus only.
    fake.wait_for("a focus list", |f| {
        matches!(
            f["msg"]["type"].as_str(),
            Some("focus_registry_updated") | Some("focus_list_resp")
        )
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let lists: Vec<Value> = fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|f| {
            matches!(
                f["msg"]["type"].as_str(),
                Some("focus_registry_updated") | Some("focus_list_resp")
            )
        })
        .cloned()
        .collect();
    assert!(!lists.is_empty());
    for list in &lists {
        let rows = list["msg"]["focuses"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "a sensitive focus left a work host (not even a pseudonymous row or a count): {list}"
        );
    }
    let texts = fake.texts();
    assert_clean("the work host's uplink", &texts, &own_words());
    assert_clean("the work host's uplink", &texts, &["cody-1"]);
    drop(driver);
    drop(sessions);
    drop(env);
}

/// A device attaches with the opaque id a held session is published under: it
/// is told why, and nothing more than the closed reason and the flag.
#[tokio::test]
async fn a_device_attaching_with_a_held_sessions_opaque_id_is_told_why_and_nothing_more() {
    let h = held().await;
    let opaque = &h.listed[0].tag;
    assert!(opaque.starts_with("focus-"));
    let refusal = h
        .refusals
        .iter()
        .find(|m| matches!(m, ServerMsg::SessionAttachRefused { tag, .. } if tag == opaque))
        .expect("the refusal to the opaque id");
    assert_stays_on_host(refusal, opaque);
    assert_eq!(
        kept_of(refusal),
        Some(("work_item".to_string(), true)),
        "{refusal:?}"
    );
    assert_eq!(
        serde_json::to_value(refusal).unwrap(),
        json!({"type": "session_attach_refused", "tag": opaque, "host": "sat",
               "reason": "stays_on_host",
               "kept": {"reason": "work_item", "shareable": true}})
    );
}

/// An id the satellite never published stays an unknown tag: no `kept`.
#[tokio::test]
async fn an_opaque_shaped_id_the_satellite_never_published_is_told_nothing() {
    let mut h = held().await;
    h.w.attach("focus-0123456789abcdef").await;
    let refusal = h.w.phone.next_matching("the refusal", is_refusal).await;
    assert_stays_on_host(&refusal, "focus-0123456789abcdef");
    assert_eq!(kept_of(&refusal), None, "{refusal:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// (c) a remote shell re-holds first
// ═════════════════════════════════════════════════════════════════════════════

/// The setting on, a device attached to an open session and shown the first
/// canary. Returns the world and that canary.
async fn attached_to_an_open_session() -> (World, String) {
    let mut w = world().await;
    w.tags().apply_setting(true, false);
    let first = canary("OPENCANARY");
    w.play("first", &first).await;
    w.push_focuses(vec![cody()]).await;
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone.next_matching("the snapshot", is_snapshot).await;
    assert!(w.phone.raw.join("\n").contains(&first));
    assert_eq!(uplink_peers(&w.sat).len(), 1, "the attach is live");
    w.phone.sync().await;
    w.phone.take_all();
    (w, first)
}

/// After a change that should cut the device off: the attach ends within 2 s,
/// told why; and the session's next output (written at once, with no wait for
/// the refusal) never reaches the device.
async fn assert_cut_off_before_the_next_output(
    w: &mut World,
    cut_at: Instant,
    expect_kept: &str,
) -> String {
    let second = canary("AFTERCANARY");
    let path = w.sat.tmp.path().join("after.jsonl");
    std::fs::write(
        &path,
        canary_turn(&second)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect::<String>(),
    )
    .unwrap();
    w.driver.send(&cue(&path, "")).await;
    let refusal = w.phone.next_matching("the refusal", is_refusal).await;
    assert!(
        cut_at.elapsed() < Duration::from_secs(2),
        "the attach took {:?} to end",
        cut_at.elapsed()
    );
    assert_stays_on_host(&refusal, "cody-1");
    assert_eq!(
        kept_of(&refusal),
        Some((expect_kept.to_string(), true)),
        "the refusal says why: {refusal:?}"
    );
    w.driver
        .next_matching("the second turn to end", is_turn_completed)
        .await;
    let rest = {
        tokio::time::sleep(Duration::from_millis(400)).await;
        w.phone.sync().await;
        w.phone.take_all()
    };
    assert!(
        rest.iter().all(|m| !is_transcript_frame(m)),
        "a transcript frame followed the refusal: {rest:?}"
    );
    assert!(
        !w.phone.raw.join("\n").contains(&second),
        "the output written after the hold reached the device"
    );
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(200)).await;
    second
}

#[tokio::test]
async fn a_remote_shell_mark_ends_an_open_attach_within_2_s_and_the_next_output_never_reaches_the_device(
) {
    let (mut w, _first) = attached_to_an_open_session().await;
    let marked = Instant::now();
    // Marked before the output exists.
    w.tags().mark_tag_for("cody-1", remote_shell_now());
    assert_cut_off_before_the_next_output(&mut w, marked, "remote_shell").await;
}

#[tokio::test]
async fn following_a_remote_shell_ends_an_open_attach_within_2_s_and_the_next_output_never_reaches_the_device(
) {
    let (mut w, _first) = attached_to_an_open_session().await;
    let held_at = Instant::now();
    let hold = w.tags().hold_sensitive("cody-1");
    assert_cut_off_before_the_next_output(&mut w, held_at, "remote_shell").await;
    drop(hold);
}

#[tokio::test]
async fn a_remote_shell_mark_re_keeps_an_explicitly_shared_session_and_audits_it() {
    let mut w = world().await;
    let audit = w.sat.configure_sharing(SharingSetting {
        share_sessions_with_devices: true,
        ..SharingSetting::default()
    });
    // A session that has shown remote-shell output is held; the owner shares it.
    w.tags().mark_tag_for("cody-1", remote_shell_now());
    let first = canary("EXPLICITCANARY");
    w.play("first", &first).await;
    w.push_focuses(vec![cody()]).await;
    w.tags().share_session("cody-1", "cody").unwrap();
    // The device sees what the owner shared.
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone.next_matching("the snapshot", is_snapshot).await;
    assert!(w.phone.raw.join("\n").contains(&first));
    w.phone.sync().await;
    w.phone.take_all();

    // More remote-shell output: a new mark (outside the throttle's minute).
    let marked = Instant::now();
    w.tags().mark_tag_for(
        "cody-1",
        MarkReason::remote_shell(
            Some("production".into()),
            Utc::now() + chrono::Duration::seconds(120),
        ),
    );
    assert_cut_off_before_the_next_output(&mut w, marked, "remote_shell").await;

    let events: Vec<Value> = std::fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|e: &Value| e["event"] == "auto_rekept")
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["new"], json!(["remote_shell"]));
    assert_ne!(events[0]["tag"], "cody-1", "audited by the opaque id");
}

// ═════════════════════════════════════════════════════════════════════════════
// (d) Keep and Share change what the primary lists
// ═════════════════════════════════════════════════════════════════════════════

/// The satellite's focus lists the watcher (a subscriber on the primary) has
/// been sent, newest last.
fn watcher_lists(w: &World) -> Vec<Vec<FocusMeta>> {
    focus_lists_for(&w.watcher.raw, "sat")
}

async fn watcher_waits_for(
    w: &mut World,
    what: &str,
    pred: impl Fn(&[FocusMeta]) -> bool,
) -> Vec<FocusMeta> {
    let found = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = w
                .watcher
                .next_matching(what, |m| {
                    matches!(m, ServerMsg::FocusRegistryUpdated { host, .. } if host.as_deref() == Some("sat"))
                })
                .await;
            if let ServerMsg::FocusRegistryUpdated { focuses, .. } = msg {
                if pred(&focuses) {
                    return focuses;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("not within 5 s: {what}"));
    found
}

#[tokio::test]
async fn keeping_an_open_session_ends_the_attach_within_2_s_and_the_primary_lists_it_once_under_an_opaque_id(
) {
    let (mut w, _first) = attached_to_an_open_session().await;
    // The primary lists it under its real tag while it is open.
    watcher_waits_for(&mut w, "the open listing", |f| {
        f.iter().any(|m| m.tag == "cody-1")
    })
    .await;
    w.watcher.take_all();

    let kept_at = Instant::now();
    w.tags().keep_session("cody-1").unwrap();
    let refusal = w.phone.next_matching("the refusal", is_refusal).await;
    assert!(
        kept_at.elapsed() < Duration::from_secs(2),
        "the attach took {:?} to end",
        kept_at.elapsed()
    );
    assert_stays_on_host(&refusal, "cody-1");
    assert_eq!(kept_of(&refusal), Some(("kept_by_you".to_string(), true)));

    let listed = watcher_waits_for(&mut w, "the opaque listing", |f| {
        !f.iter().any(|m| m.tag == "cody-1")
    })
    .await;
    assert_eq!(listed.len(), 1, "the focus is listed once: {listed:?}");
    assert!(listed[0].tag.starts_with("focus-"), "{listed:?}");
    assert_eq!(listed[0].label, None);
    assert_eq!(listed[0].session_summary, None);
    assert_eq!(listed[0].display_name, "cody");
    // And it stays that way: nothing later lists the real tag again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.watcher.sync().await;
    for list in watcher_lists(&w)
        .iter()
        .skip_while(|l| l.iter().any(|m| m.tag == "cody-1"))
    {
        assert!(!list.iter().any(|m| m.tag == "cody-1"), "{list:?}");
        assert_eq!(list.len(), 1);
    }
}

#[tokio::test]
async fn sharing_a_held_session_has_the_primary_list_it_once_under_its_real_tag_within_5_s() {
    let mut w = world().await;
    w.tags().mark_tag_for("cody-1", work_item_now());
    let canary = canary("SHARECANARY");
    w.play("one", &canary).await;
    w.push_focuses(vec![cody()]).await;
    let held = watcher_waits_for(&mut w, "the opaque listing", |f| {
        f.len() == 1 && f[0].tag.starts_with("focus-")
    })
    .await;
    assert_eq!(held[0].label, None);
    w.watcher.take_all();

    w.tags().share_session("cody-1", "cody").unwrap();
    let listed = watcher_waits_for(&mut w, "the real listing", |f| {
        f.iter().any(|m| m.tag == "cody-1")
    })
    .await;
    assert_eq!(listed.len(), 1, "the focus is listed once: {listed:?}");
    assert_eq!(listed[0].label.as_deref(), Some(LABEL));

    // And the device can now attach and read it.
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone.next_matching("the snapshot", is_snapshot).await;
    assert!(w.phone.raw.join("\n").contains(&canary));
}

// ═════════════════════════════════════════════════════════════════════════════
// (e) a primary that still lists a now-kept focus, and a satellite that is gone
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_primary_that_still_lists_a_now_kept_focus_is_answered_stays_on_host_and_no_text() {
    let u = uplinked(None).await;
    u.sat.tags().apply_setting(true, false);
    // Open: a transcript is served (the control).
    u.fake.request(
        "open-1",
        ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        },
    );
    let served = u.fake.reply_to("open-1").await;
    assert_eq!(served["msg"]["type"], "session_turns", "{served}");

    // The owner keeps it. The primary, which still lists the real tag, asks again.
    u.sat.tags().keep_session("cody-1").unwrap();
    let before = u.fake.texts().len();
    u.fake.request(
        "kept-1",
        ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: None,
            approval_cards: false,
        },
    );
    let refused = u.fake.reply_to("kept-1").await;
    assert_eq!(
        refused["msg"],
        json!({"type": "session_attach_refused", "tag": "cody-1", "host": "sat",
               "reason": "stays_on_host",
               "kept": {"reason": "kept_by_you", "shareable": true}}),
        "{refused}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Of everything sent after the keep, only that refusal names the session at
    // all; no transcript, label, summary or name.
    let after: Vec<String> = u.fake.texts().into_iter().skip(before).collect();
    for text in &after {
        assert!(!text.contains("session_turns"), "{text}");
        assert!(!text.contains("session_turn_delta"), "{text}");
        for word in own_words() {
            assert!(!text.contains(word), "{text}");
        }
        if text.contains("\"tag\":\"cody-1\"") {
            assert!(text.contains("session_attach_refused"), "{text}");
        }
    }
    assert_clean("the uplink after the keep", &after, &[&u.canary]);
    u.sat.session_mgr.lock().unwrap().kill_all_on_shutdown();
}

#[tokio::test]
async fn a_satellite_that_is_gone_tells_a_device_nothing_of_a_session_the_primary_still_lists() {
    let mut w = world().await;
    w.tags().apply_setting(true, false);
    let canary = canary("GONECANARY");
    w.play("one", &canary).await;
    w.push_focuses(vec![cody()]).await;
    let listed = w.list_focuses().await;
    assert_eq!(
        focus_tags(&listed),
        ["cody-1"],
        "the primary has learned the real tag"
    );
    // Kept, and the satellite goes away before the primary hears of it.
    w.tags().keep_session("cody-1").unwrap();
    // The satellite is revoked: its uplink closes, and it does not come back.
    w.primary
        .registry
        .revoke("sat", RevokedBy::Operator)
        .expect("the satellite is revoked");
    let router = Arc::clone(&w.primary.hub);
    Rig::wait_until("the satellite to be gone", || {
        !router.router().is_connected("sat")
    })
    .await;
    let phone = &mut w.phone;
    phone.take_all();
    // What the device was told while the session was still open is its own;
    // what matters is what it is told from here on.
    let told_before = phone.raw.len();
    phone
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: Some("sat".into()),
            approval_cards: false,
        })
        .await;
    phone
        .send(&ClientMsg::FocusList {
            host: Some("sat".into()),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone.sync().await;
    let seen = phone.take_all();
    assert!(
        seen.iter().all(|m| !is_transcript_frame(m)
            && !matches!(
                m,
                ServerMsg::FocusListResp { .. }
                    | ServerMsg::FocusRegistryUpdated { .. }
                    | ServerMsg::FocusCreated { .. }
            )),
        "nothing about the session, only a refusal or host-unavailable: {seen:?}"
    );
    assert!(seen.iter().any(|m| matches!(
        m,
        ServerMsg::HostUnavailable { .. } | ServerMsg::SessionAttachRefused { .. }
    )));
    assert_clean("the device", &phone.raw, &[&canary]);
    assert_clean("the device", &phone.raw[told_before..], &own_words());
}

// ═════════════════════════════════════════════════════════════════════════════
// (f) built-ins are not sessions a device lists
// ═════════════════════════════════════════════════════════════════════════════

const BUILT_INS: [(&str, &str); 7] = [
    ("fred", "fred"),
    ("teri", "teri"),
    ("mother", "mother"),
    ("perri", "perri"),
    ("huey", "huey"),
    ("teri-picks", "claude"),
    ("huey-run", "claude"),
];

fn every_built_in_and_one_normal() -> Vec<FocusMeta> {
    let mut all: Vec<FocusMeta> = BUILT_INS.iter().map(|(t, a)| builtin(t, a)).collect();
    all.push(cody());
    all
}

async fn built_ins_world() -> World {
    let mut w = world_with(every_built_in_and_one_normal()).await;
    // Sessions of the built-ins' tags exist too (stand-ins that just sleep).
    {
        let mut mgr = w.sat.session_mgr.lock().unwrap();
        for (tag, _) in BUILT_INS {
            mgr.spawn_program_for_test(tag, "/bin/sleep".into(), vec!["30".into()])
                .unwrap_or_else(|e| panic!("stand-in for {tag}: {e}"));
        }
    }
    w.tags().apply_setting(true, true);
    w.push_focuses(every_built_in_and_one_normal()).await;
    w
}

fn assert_no_built_in_in_lists(who: &str, raw: &[String]) {
    for v in raw_json(raw) {
        let ty = v["type"].as_str().unwrap_or_default();
        if !matches!(
            ty,
            "focus_registry_updated" | "focus_list_resp" | "focus_created" | "session_list_resp"
        ) {
            continue;
        }
        for (tag, _) in BUILT_INS {
            assert!(!names_tag(&v, tag), "{who} was sent {tag:?} in a {ty}: {v}");
        }
    }
}

#[tokio::test]
async fn a_paired_devices_focus_and_session_lists_name_no_built_in() {
    let mut w = built_ins_world().await;
    let focuses = w.list_focuses().await;
    assert_eq!(focus_tags(&focuses), ["cody-1"]);
    w.phone
        .send(&ClientMsg::SessionList {
            host: Some("sat".into()),
        })
        .await;
    match w
        .phone
        .next_matching("the session list", |m| {
            matches!(m, ServerMsg::SessionListResp { .. })
        })
        .await
    {
        ServerMsg::SessionListResp { sessions, .. } => {
            let tags: Vec<&str> = sessions.iter().map(|s| s.tag.as_str()).collect();
            assert!(tags.contains(&"cody-1"), "{tags:?}");
            for (built_in, _) in BUILT_INS {
                assert!(!tags.contains(&built_in), "{built_in} is listed: {tags:?}");
            }
        }
        _ => unreachable!(),
    }
    w.settle().await;
    assert_no_built_in_in_lists("the paired device", &w.phone.raw);
}

#[tokio::test]
async fn what_the_satellite_publishes_to_the_primary_names_no_built_in() {
    let mut w = built_ins_world().await;
    // The published list reaches subscribers on the primary.
    watcher_waits_for(&mut w, "the published list", |f| {
        f.iter().any(|m| m.tag == "cody-1")
    })
    .await;
    w.settle().await;
    assert_no_built_in_in_lists("a subscriber on the primary", &w.watcher.raw);
    let frames = w.broadcast_frames().await;
    assert_no_built_in_in_lists("the primary's broadcast", &frames);
    assert!(!watcher_lists(&w).is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// (g) an older satellite's frame shape is still taken in
// ═════════════════════════════════════════════════════════════════════════════

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Craft {
    ws: WsStream,
    frames: Vec<Value>,
}

impl Craft {
    async fn admit(primary: &Rig, name: &str, egress: Egress) -> Craft {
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
        let mut req = format!("ws://127.0.0.1:{}/", primary.ws_port)
            .into_client_request()
            .expect("a request");
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", r.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the WebSocket upgrade completes");
        let mut c = Craft { ws, frames: vec![] };
        c.client(json!({
            "type": "hello", "client_id": "crafted-satellite",
            "protocol_version": PROTOCOL_VERSION,
            "role": {"kind": "satellite", "host": name, "egress": egress.as_str()},
        }))
        .await;
        c.client(serde_json::to_value(Conn::subscribe(vec![])).unwrap())
            .await;
        let start = Instant::now();
        while !c
            .frames
            .iter()
            .any(|f| f["msg"]["type"] == "device_admin_level")
        {
            assert!(
                start.elapsed() < READ_TIMEOUT,
                "not admitted: {:?}",
                c.frames
            );
            c.listen(Duration::from_millis(50)).await;
        }
        Rig::wait_until("the crafted satellite to be registered", || {
            primary.hub.router().is_connected(name)
        })
        .await;
        c
    }

    async fn client(&mut self, msg: Value) {
        let frame = json!({"uplink": "client", "msg": msg});
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .unwrap();
    }

    async fn publish(&mut self, msg: &ServerMsg) -> bool {
        let frame = json!({"uplink": "publish", "msg": msg});
        self.ws.send(Message::Text(frame.to_string())).await.is_ok()
    }

    async fn listen(&mut self, window: Duration) {
        let end = Instant::now() + window;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match tokio::time::timeout(left, self.ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    self.frames
                        .push(serde_json::from_str(&t).expect("a JSON frame"));
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(_))) | Ok(None) | Err(_) => return,
            }
        }
    }
}

#[tokio::test]
async fn an_older_satellites_focus_list_with_built_ins_in_it_is_still_accepted_by_the_primary() {
    let primary = Rig::new().await;
    let mut old = Craft::admit(&primary, "kobe", Egress::Personal).await;
    let mut watcher = primary.unix(vec![], false).await;
    watcher.take_all();
    let dropped_before = primary.hub.router().drops.publish.load(Ordering::Relaxed);

    // What an older satellite sent: its own built-ins among the focuses, as that
    // daemon's network filter left them (the Fred and Teri tags and Huey's stand-in
    // id, names reduced to the agent's).
    let focuses: Vec<FocusMeta> = vec![
        builtin("fred", "fred"),
        builtin("teri", "teri"),
        builtin("focus-0123456789abcdef", "huey"),
        builtin("mother", "mother"),
        builtin("perri", "perri"),
        serde_json::from_value(json!({
            "tag": "cody-1", "display_name": "Cody", "agent_name": "cody", "is_built_in": false,
        }))
        .unwrap(),
    ];
    assert!(
        old.publish(&ServerMsg::FocusRegistryUpdated {
            focuses,
            host: Some("kobe".into()),
        })
        .await
    );
    // A frame behind it proves the publish path was open.
    assert!(
        old.publish(&ServerMsg::MotherJobs {
            jobs: vec![serde_json::from_value(json!({
                "id": "0123456789abcdef", "state": "running", "title": "an ordinary job",
            }))
            .unwrap()],
            host: Some("kobe".into()),
        })
        .await
    );
    let accepted = watcher
        .next_matching("the older satellite's list", |m| {
            matches!(m, ServerMsg::FocusRegistryUpdated { host, .. } if host.as_deref() == Some("kobe"))
        })
        .await;
    match accepted {
        ServerMsg::FocusRegistryUpdated { focuses, .. } => {
            assert!(focuses.iter().any(|m| m.tag == "cody-1"));
        }
        _ => unreachable!(),
    }
    watcher
        .next_matching("the ordinary frame", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await;
    assert_eq!(
        primary.hub.router().drops.publish.load(Ordering::Relaxed),
        dropped_before,
        "the primary counted the older list as a drop"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// (h) the audit and the log
// ═════════════════════════════════════════════════════════════════════════════

struct Audited {
    w: World,
    canary: String,
    audit: PathBuf,
}

/// A session with a canary in its transcript and terminal audit, taken through
/// every state change that is audited.
async fn audited() -> Audited {
    let mut w = world().await;
    let canary = canary("AUDITCANARY");
    // The owner turned the setting on in config.toml before this start.
    let audit = w.sat.configure_sharing(SharingSetting {
        share_sessions_with_devices: true,
        ..SharingSetting::default()
    });
    // Back-fill: an old registry entry, and a terminal audit that carries the
    // session's text in the fields a careless reader might copy.
    let terminal = w.sat.tmp.path().join("audit").join("terminal.jsonl");
    std::fs::write(
        &terminal,
        format!(
            concat!(
                r#"{{"ts":"2026-12-01T09:00:00Z","event":"opened","terminal_id":"T1","kind":"ecs"}}"#,
                "\n",
                r#"{{"ts":"2026-12-01T09:00:01Z","event":"connected","terminal_id":"T1","target":{{"environment":"production"}}}}"#,
                "\n",
                r#"{{"ts":"2026-12-01T09:01:00Z","event":"delivery","terminal_id":"T1","follower":"cody-1","bytes":9,"text":"{canary}","output":"{canary}"}}"#,
                "\n"
            ),
            canary = canary
        ),
    )
    .unwrap();

    w.play("one", &canary).await;
    w.push_focuses(vec![cody()]).await;
    w.tags().mark_tag_for("cody-1", remote_shell_now());
    w.tags().share_session("cody-1", "cody").unwrap();
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone.next_matching("the snapshot", is_snapshot).await;
    // More remote-shell output: re-kept.
    w.tags().mark_tag_for(
        "cody-1",
        MarkReason::remote_shell(
            Some("production".into()),
            Utc::now() + chrono::Duration::seconds(120),
        ),
    );
    w.phone.next_matching("the refusal", is_refusal).await;
    // The operator app keeps it, and turns sharing off, through the daemon's hub.
    let hub = Arc::clone(w.sat.server.sharing().expect("the satellite's sharing hub"));
    hub.set_config_path(w.sat.tmp.path().join("config.toml"));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let answer = hub
        .reply(
            &ClientMsg::SessionSharingSet {
                request_id: "k".into(),
                tag: "cody-1".into(),
                action: SharingAction::Keep,
                gesture: None,
                operator_nonce: None,
            },
            PeerTrust::OperatorApp,
            Some(Ok(())),
            None,
            "op-app",
            &tx,
        )
        .expect("an answer");
    assert!(
        matches!(answer, ServerMsg::DeviceSharingResult { ok: true, .. }),
        "{answer:?}"
    );
    let answer = hub
        .reply(
            &ClientMsg::DeviceSharingSet {
                request_id: "s".into(),
                share_sessions_with_devices: false,
                also_share_remote_shell_sessions: false,
                gesture: Some(SharingGesture::Click),
                operator_nonce: None,
            },
            PeerTrust::OperatorApp,
            Some(Ok(())),
            None,
            "op-app",
            &tx,
        )
        .expect("an answer");
    assert!(
        matches!(answer, ServerMsg::DeviceSharingResult { ok: true, .. }),
        "{answer:?}"
    );
    w.tags().backfill_reasons(&terminal);
    w.settle().await;
    Audited { w, canary, audit }
}

fn audit_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("an audit line is JSON"))
        .collect()
}

#[tokio::test]
async fn the_sharing_audit_records_what_happened_and_none_of_the_sessions_text() {
    let a = audited().await;
    let events = audit_events(&a.audit);
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    for wanted in [
        "setting_changed",
        "auto_rekept",
        "session_kept",
        "reasons_backfilled",
    ] {
        assert!(names.contains(&wanted), "no {wanted} in {names:?}");
    }
    let by_config = events
        .iter()
        .find(|e| e["event"] == "setting_changed" && e["via"] == "config");
    assert!(
        by_config.is_some(),
        "the hand edit of the config is audited: {events:?}"
    );
    let by_app = events
        .iter()
        .find(|e| e["event"] == "setting_changed" && e["via"] == "app")
        .expect("the app's change is audited");
    assert_eq!(by_app["gesture"], "click");

    let text = std::fs::read_to_string(&a.audit).unwrap();
    assert!(
        !text.contains(&a.canary),
        "the sharing audit holds session text"
    );
    for word in own_words() {
        assert!(!text.contains(word), "the sharing audit holds {word:?}");
    }
    assert!(
        !text.contains("cody-1"),
        "a sensitive session is audited by its opaque id, never its tag"
    );
    // Every field of every line is a closed fact: no free text.
    for e in &events {
        for (key, value) in e.as_object().unwrap() {
            if let Some(s) = value.as_str() {
                assert!(s.len() <= 40, "{key} is {} bytes: {s}", s.len());
            }
        }
    }
    let _ = a.w;
}

#[tokio::test]
async fn nothing_of_the_session_is_in_the_daemons_log_even_at_trace() {
    let a = audited().await;
    // The capture records at TRACE, from std threads too.
    let probe = canary("LOGPROBE");
    let p = probe.clone();
    std::thread::spawn(move || tracing::trace!("{p}"))
        .join()
        .unwrap();
    let logs = captured_logs();
    assert!(
        logs.contains(&probe),
        "the TRACE capture did not record a trace line from a std thread"
    );
    assert!(
        !logs.contains(&a.canary),
        "a log line holds the session's text:\n{}",
        logs.lines()
            .filter(|l| l.contains(&a.canary))
            .take(5)
            .collect::<Vec<_>>()
            .join("\n")
    );
    let _ = a.w;
}

// ═════════════════════════════════════════════════════════════════════════════
// (i) a paired device asks a satellite's session list through the primary
// ═════════════════════════════════════════════════════════════════════════════
//
// What limits a routed `SessionList` (router.rs): `MAX_OUTSTANDING_PER_REQUESTER`
// open requests per device connection, `MAX_OUTSTANDING_PER_HOST` per satellite,
// a 10 s expiry on each. There is no per-second rate for this verb (only
// attaches have one). Over a cap the answer is `HostUnavailable { busy }`.

/// One session of the satellite and the text that must stay with it.
struct Hidden {
    tag: String,
    marker: String,
}

struct RoutedWorld {
    phone: Conn,
    driver: Conn,
    _sessions: Vec<SatelliteSessions>,
    kobe: Sat,
    hidden: Vec<Hidden>,
    primary: Rig,
}

fn session_meta(tag: &str, marker: &str, project: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": format!("Name {marker}"), "agent_name": "cody",
        "is_built_in": false, "project_path": project,
        "label": format!("Label {marker}"), "session_summary": format!("Summary {marker}"),
    }))
    .unwrap()
}

/// Start `tag` under the fake `claude` on `sat`.
fn start_session(sat: &Sat, tag: &str, view: &str) {
    install_fake_claude();
    let work = sat.tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    sat.session_mgr
        .lock()
        .unwrap()
        .spawn_session(
            tag.into(),
            "cody".into(),
            view.into(),
            Some(work),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("{tag} starts: {e}"));
}

const ORDINARY: &str = "ok-1";
const ORDINARY_VIEW: &str = "ordinary view";

/// A personal satellite "kobe" with: an ordinary session (one turn done, so its
/// activity counters exist), five that the sharing rules withhold (a work-item
/// mark, a remote shell, an unreasoned mark, one kept on the Mac, one in a
/// protected repo) and four built-in focuses; and a paired phone.
async fn routed_world(act: bool) -> RoutedWorld {
    let primary = Rig::with_sessions().await;
    let kobe = join(&primary, "kobe", Egress::Personal).await;
    let sessions = vec![SatelliteSessions(Arc::clone(&kobe.session_mgr))];
    start_session(&kobe, ORDINARY, ORDINARY_VIEW);
    let mut metas = vec![session_meta(ORDINARY, "ordinary", "/code/blog")];
    let mut hidden = Vec::new();
    let reasons: [(&str, Option<MarkReason>); 5] = [
        ("held", Some(work_item_now())),
        ("shell", Some(remote_shell_now())),
        (
            "unreasoned",
            Some(MarkReason::new(MarkCode::NoReasonRecorded, Utc::now())),
        ),
        ("kept", None),
        ("phi", None),
    ];
    kobe.configure_sharing(SharingSetting::default());
    for (kind, reason) in reasons {
        let marker = canary(&kind.to_uppercase());
        let tag = format!("{kind}-{marker}");
        let project = if kind == "phi" {
            "/code/admin-portal"
        } else {
            "/code/other"
        };
        start_session(&kobe, &tag, &format!("view {marker}"));
        metas.push(session_meta(&tag, &marker, project));
        if let Some(r) = reason {
            kobe.tags().mark_tag_for(&tag, r);
        }
        if kind == "kept" {
            kobe.tags().keep_session(&tag).expect("kept");
        }
        hidden.push(Hidden { tag, marker });
    }
    {
        let mut mgr = kobe.session_mgr.lock().unwrap();
        for (tag, _) in BUILT_INS.iter().take(4) {
            mgr.spawn_program_for_test(tag, "/bin/sleep".into(), vec!["30".into()])
                .unwrap_or_else(|e| panic!("stand-in for {tag}: {e}"));
            metas.push(builtin(tag, tag));
        }
        mgr.set_focus_registry(metas.clone());
    }
    let mut driver = Rig::unix_at(&kobe.socket, vec![]).await;
    driver
        .send(&ClientMsg::SessionAttach {
            tag: ORDINARY.into(),
            host: None,
            approval_cards: false,
        })
        .await;
    driver.sync().await;
    let path = kobe.tmp.path().join("turn.jsonl");
    std::fs::write(&path, format!("{}\n", text_line("a turn"))).unwrap();
    driver
        .send(&ClientMsg::SessionSend {
            tag: ORDINARY.into(),
            text: format!("TRANSCRIPT:{} ", path.display()),
            images: Vec::new(),
            client_ref: None,
        })
        .await;
    driver
        .next_matching("the turn to end", is_turn_completed)
        .await;
    driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: metas,
        })
        .await;
    driver.sync().await;

    let token = if act {
        watch::act_phone(&primary, "Phone").minted.token
    } else {
        primary.mint_device("Phone").token
    };
    let mut phone = primary.device(&token, &[], vec![]).await;
    phone.take_all();
    RoutedWorld {
        phone,
        driver,
        _sessions: sessions,
        kobe,
        hidden,
        primary,
    }
}

impl RoutedWorld {
    async fn list(phone: &mut Conn, host: &str) -> ServerMsg {
        phone
            .send(&ClientMsg::SessionList {
                host: Some(host.into()),
            })
            .await;
        phone
            .next_matching("the answer", |m| {
                matches!(
                    m,
                    ServerMsg::SessionListResp { .. } | ServerMsg::HostUnavailable { .. }
                )
            })
            .await
    }

    /// Everything withheld, in every frame the phone was sent so far.
    fn assert_phone_clean(&self) {
        for h in &self.hidden {
            assert_clean("the paired device", &self.phone.raw, &[&h.marker, &h.tag]);
        }
        let seen = raw_json(&self.phone.raw);
        for v in &seen {
            for (built_in, _) in BUILT_INS.iter().take(4) {
                if matches!(
                    v["type"].as_str(),
                    Some("session_list_resp" | "focus_list_resp" | "focus_registry_updated")
                ) {
                    assert!(!names_tag(v, built_in), "{built_in} in {v}");
                }
            }
        }
    }
}

async fn ordinary_row_only(act: bool) {
    let mut w = routed_world(act).await;
    let m = RoutedWorld::list(&mut w.phone, "kobe").await;
    let ServerMsg::SessionListResp { sessions, host } = m else {
        panic!("not a list: {m:?}");
    };
    assert_eq!(host.as_deref(), Some("kobe"), "stamped with the host");
    let tags: Vec<&str> = sessions.iter().map(|s| s.tag.as_str()).collect();
    assert_eq!(tags, [ORDINARY], "exactly the ordinary session");
    let row = &sessions[0];
    assert_eq!(row.view_name, ORDINARY_VIEW);
    assert!(
        row.agent_turns.is_some()
            && row.agent_messages.is_some()
            && row.agent_problems.is_some()
            && row.activity_epoch.is_some(),
        "the activity fields are present: {row:?}"
    );
    // Ask again after the world has settled and let everything else arrive.
    w.phone
        .send(&ClientMsg::FocusList {
            host: Some("kobe".into()),
        })
        .await;
    w.phone
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    w.driver.sync().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    w.phone.sync().await;
    w.assert_phone_clean();
    // The control: the phone could see the ordinary session (so the absence of
    // the others is the rule's doing).
    assert!(
        w.phone.raw.iter().any(|f| f.contains(ORDINARY)),
        "control: the ordinary session was shown"
    );
}

#[tokio::test]
async fn a_view_device_asking_a_satellites_session_list_gets_the_ordinary_row_only() {
    ordinary_row_only(false).await;
}

#[tokio::test]
async fn an_act_device_asking_a_satellites_session_list_gets_the_ordinary_row_only() {
    ordinary_row_only(true).await;
}

#[tokio::test]
async fn a_satellite_that_shares_nothing_answers_with_an_empty_list() {
    let primary = Rig::with_sessions().await;
    let osaka = join(&primary, "osaka", Egress::Personal).await;
    let _sessions = SatelliteSessions(Arc::clone(&osaka.session_mgr));
    let marker = canary("ONLYKEPT");
    start_session(&osaka, &format!("kept-{marker}"), &format!("view {marker}"));
    osaka.configure_sharing(SharingSetting::default());
    osaka
        .tags()
        .keep_session(&format!("kept-{marker}"))
        .unwrap();
    osaka
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![session_meta(
            &format!("kept-{marker}"),
            &marker,
            "/code/x",
        )]);
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;
    match RoutedWorld::list(&mut phone, "osaka").await {
        ServerMsg::SessionListResp { sessions, .. } => {
            assert!(
                sessions.is_empty(),
                "an empty list, never rows: {sessions:?}"
            )
        }
        other => panic!("{other:?}"),
    }
    phone.sync().await;
    assert_clean("the paired device", &phone.raw, &[&marker]);
}

#[tokio::test]
async fn a_work_satellites_session_list_is_refused_to_a_device_and_nothing_of_it_arrives() {
    let primary = Rig::with_sessions().await;
    let work = join(&primary, "kobe", Egress::Work).await;
    let _sessions = SatelliteSessions(Arc::clone(&work.session_mgr));
    let marker = canary("WORKROW");
    start_session(&work, &format!("w-{marker}"), &format!("view {marker}"));
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;
    match RoutedWorld::list(&mut phone, "kobe").await {
        ServerMsg::HostUnavailable { host, reason } => {
            assert_eq!(host, "kobe");
            assert_eq!(reason, HostUnavailableReason::EgressMetadata);
        }
        other => panic!("a closed refusal expected, not {other:?}"),
    }
    // What a work host does publish about sessions is metadata only: the
    // activity fields, view name and session id are absent.
    let info: nostromo::ipc::protocol::SessionInfo = serde_json::from_value(json!({
        "tag": format!("w-{marker}"), "agent_name": "cody", "view_name": format!("view {marker}"),
        "session_id": "sess-1", "alive": true, "remote_control": false, "state": "idle",
        "agent_turns": 3, "agent_messages": 2, "agent_problems": 1, "activity_epoch": "epoch-1",
    }))
    .unwrap();
    work.server.broadcast(ServerMsg::SessionListResp {
        sessions: vec![info],
        host: None,
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    phone.sync().await;
    let lists: Vec<Value> = raw_json(&phone.raw)
        .into_iter()
        .filter(|v| v["type"] == "session_list_resp")
        .collect();
    assert!(
        !lists.is_empty(),
        "control: the metadata rows were published"
    );
    for v in lists {
        {
            for row in v["sessions"].as_array().into_iter().flatten() {
                for field in [
                    "agent_turns",
                    "agent_messages",
                    "agent_problems",
                    "activity_epoch",
                    "session_id",
                ] {
                    assert!(row.get(field).is_none_or(Value::is_null), "{field}: {row}");
                }
                assert_eq!(row["view_name"], "", "{row}");
            }
        }
    }
    assert_clean("the paired device", &phone.raw, &[&marker]);
}

#[tokio::test]
async fn an_unknown_or_gone_host_is_a_closed_answer_not_a_hang() {
    let primary = Rig::with_sessions().await;
    let _gone = join(&primary, "gone", Egress::Personal).await;
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;
    primary
        .registry
        .revoke("gone", RevokedBy::Operator)
        .expect("the satellite is revoked");
    Rig::wait_until("the uplink to drop", || {
        !primary.hub.router().is_connected("gone")
    })
    .await;
    for host in ["nope", "gone"] {
        let m = within_answer(&mut phone, host).await;
        assert!(
            matches!(
                m,
                ServerMsg::HostUnavailable {
                    reason: HostUnavailableReason::NotConnected,
                    ..
                }
            ),
            "{host}: {m:?}"
        );
    }
}

async fn within_answer(phone: &mut Conn, host: &str) -> ServerMsg {
    tokio::time::timeout(Duration::from_secs(5), RoutedWorld::list(phone, host))
        .await
        .expect("an answer, not a hang")
}

/// A satellite that does not filter (a modified one): its routed answer names a
/// built-in focus. The primary's own checks (the ingest check on a reply and the
/// device's outbound filter) keep it from the device, whatever the satellite did.
#[tokio::test]
async fn a_crafted_satellites_routed_list_that_names_a_built_in_never_reaches_a_device() {
    let primary = Rig::with_sessions().await;
    let mut craft = Craft::admit(&primary, "kobe", Egress::Personal).await;
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;
    phone.take_all();
    phone
        .send(&ClientMsg::SessionList {
            host: Some("kobe".into()),
        })
        .await;
    let start = Instant::now();
    let id = loop {
        craft.listen(Duration::from_millis(50)).await;
        if let Some(f) = craft.frames.iter().find(|f| f["uplink"] == "request") {
            break f["id"].as_str().unwrap().to_string();
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "no request: {:?}",
            craft.frames
        );
    };
    let marker = canary("BUILTINROW");
    let row = |tag: &str, agent: &str, view: &str| {
        serde_json::from_value::<nostromo::ipc::protocol::SessionInfo>(json!({
            "tag": tag, "agent_name": agent, "view_name": view, "alive": true,
            "remote_control": false, "state": "idle",
        }))
        .unwrap()
    };
    let reply = nostromo::ipc::uplink_wire::UplinkFrame::Reply {
        id,
        msg: ServerMsg::SessionListResp {
            sessions: vec![row("cody-1", "cody", "fine"), row("fred", "fred", &marker)],
            host: Some("kobe".into()),
        },
    };
    craft
        .ws
        .send(Message::Text(serde_json::to_string(&reply).unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone.sync().await;
    assert_clean("the paired device", &phone.raw, &[&marker]);
    for v in raw_json(&phone.raw) {
        assert!(!names_tag(&v, "fred"), "{v}");
    }
}

#[test]
fn a_devices_flood_of_session_lists_is_bounded_per_connection_closed_and_starves_nothing() {
    use nostromo::ipc::router::{Routed, Router, MAX_OUTSTANDING_PER_REQUESTER};
    use tokio::sync::mpsc::unbounded_channel;

    let router = Router::new();
    let mut hosts = Vec::new();
    for h in ["kobe", "osaka", "sendai"] {
        let (tx, rx) = unbounded_channel();
        router.register(h, Egress::Personal, tx);
        hosts.push(rx); // a satellite that never answers
    }
    let (phone_tx, _phone_rx) = unbounded_channel::<ServerMsg>();
    let (other_tx, _other_rx) = unbounded_channel::<ServerMsg>();
    let ask = |host: &str, conn: &str, tx: &_, now| {
        router.route_for_device(
            host,
            ClientMsg::SessionList {
                host: Some(host.into()),
            },
            tx,
            conn,
            now,
            Some("dev"),
        )
    };
    let t0 = std::time::Instant::now();
    let (mut sent, mut busy) = (0, 0);
    // Three satellites at once, every second for ten seconds (injected clock).
    for second in 0..10u64 {
        let now = t0 + Duration::from_secs(second);
        for h in ["kobe", "osaka", "sendai"] {
            match ask(h, "phone", &phone_tx, now) {
                Routed::Sent => sent += 1,
                Routed::Unavailable(HostUnavailableReason::Busy) => busy += 1,
                other => panic!("{other:?}"),
            }
        }
        // Whatever the flood, an Act send of the same device does not use the
        // request slots at all.
        assert!(router
            .send_act(
                "kobe",
                format!("act-{second}"),
                "dev",
                ClientMsg::SessionList { host: None }
            )
            .is_ok());
    }
    // Another device's list, in the middle of the window, is not starved: the
    // cap is per connection, so the flood took none of its slots.
    assert_eq!(
        ask("kobe", "other", &other_tx, t0 + Duration::from_secs(5)),
        Routed::Sent,
        "another device is not starved"
    );
    // The cap is per connection, held for the 10 s expiry, then it frees.
    assert_eq!(sent, MAX_OUTSTANDING_PER_REQUESTER, "{sent} {busy}");
    assert_eq!(sent + busy, 30);
    let later = t0 + Duration::from_secs(25);
    assert_eq!(ask("kobe", "phone", &phone_tx, later), Routed::Sent);
}

#[tokio::test]
async fn a_watch_token_cannot_ask_a_satellites_session_list_and_its_snapshot_carries_no_withheld_row(
) {
    let w = routed_world(false).await;
    let watch_tok = watch::mint_watch(&w.primary, "Watch");
    // The snapshot is the only place satellite rows reach a watch.
    let snapshot = watch::snapshot_frames(w.primary.ws_port, &watch_tok.token).await;
    let text = serde_json::to_string(&snapshot).unwrap();
    // The control: the snapshot does carry a satellite's row (the ordinary
    // one), so the absence of the withheld ones is the rules' doing.
    assert!(
        text.contains(ORDINARY),
        "the snapshot carries no satellite row, which proves nothing: {text}"
    );
    for h in &w.hidden {
        assert!(
            !text.contains(&h.marker) && !text.contains(&h.tag),
            "{text}"
        );
    }
    // No watch endpoint takes a session-list request.
    for path in ["/v1/watch/session_list", "/v1/watch/sessions"] {
        let r = watch::exchange(
            w.primary.ws_port,
            &watch::post(path, Some(&watch_tok.token), r#"{"host":"kobe"}"#),
        )
        .await;
        assert!(r.status >= 400, "{path}: {} {}", r.status, r.text());
        for h in &w.hidden {
            assert!(!r.text().contains(&h.marker));
        }
    }
    // And a watch token gets no session list on a WebSocket either.
    let mut req = format!("ws://127.0.0.1:{}/", w.primary.ws_port)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", watch_tok.token)).unwrap(),
    );
    match tokio_tungstenite::connect_async(req).await {
        // The refusal: the upgrade itself is answered with a client error.
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert!(
                resp.status().is_client_error(),
                "a watch token is refused the WebSocket: {}",
                resp.status()
            );
        }
        Err(other) => panic!("expected an HTTP refusal, got {other:?}"),
        // Or it is let in, and then must be told nothing of a session list and
        // must not keep serving one.
        Ok((mut ws, _)) => {
            let ask = serde_json::to_string(&ClientMsg::SessionList {
                host: Some("kobe".into()),
            })
            .unwrap();
            let _ = ws.send(Message::Text(ask)).await;
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end {
                match tokio::time::timeout(Duration::from_millis(300), ws.next()).await {
                    Ok(Some(Ok(Message::Text(t)))) => {
                        assert!(!t.contains("session_list_resp"), "{t}");
                        for h in &w.hidden {
                            assert!(!t.contains(&h.marker), "{t}");
                        }
                    }
                    Ok(Some(Ok(_))) => {}
                    _ => break,
                }
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// (j) the same ask with device sharing ON (the operator's own configuration)
// ═════════════════════════════════════════════════════════════════════════════
//
// (i) runs with the default settings, where "sharing is off" alone withholds
// most rows and several rules are never exercised on their own. Here each
// satellite shares with its owner's devices, and each rule is the only thing
// standing between a row and the phone.

/// The operator's `[device_sharing]`: the setting and both sub-options on.
fn operator_setting() -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: true,
        also_share_remote_shell_sessions: true,
        also_share_unreasoned_marks: true,
    }
}

/// One session of a satellite and what the rules should do with it.
struct Case {
    kind: &'static str,
    tag: String,
    marker: String,
}

/// A personal satellite with one session of every kind, and the setting it runs.
struct Satellite {
    host: String,
    sat: Sat,
    _sessions: SatelliteSessions,
    cases: Vec<Case>,
    /// Kept so the satellite's focus registry (and its driver) stay alive.
    _driver: Conn,
}

impl Satellite {
    fn case(&self, kind: &str) -> &Case {
        self.cases.iter().find(|c| c.kind == kind).expect("a kind")
    }

    /// The tags of `kinds`, sorted.
    fn tags_of(&self, kinds: &[&str]) -> Vec<String> {
        let mut tags: Vec<String> = kinds.iter().map(|k| self.case(k).tag.clone()).collect();
        tags.sort();
        tags
    }

    /// What the rules let a device see under `setting`, by kind.
    fn shared_kinds(setting: SharingSetting, admin_portal_exempt: bool) -> Vec<&'static str> {
        let mut kinds = vec!["ordinary", "work"];
        if setting.also_share_remote_shell_sessions {
            kinds.push("shell");
        }
        if setting.also_share_unreasoned_marks {
            kinds.push("unreasoned");
        }
        if admin_portal_exempt {
            kinds.push("exempt");
        }
        kinds
    }

    /// The kinds that must never reach a device, whatever the setting.
    const NEVER: [&'static str; 4] = ["kept", "withheld", "restricted", "phi"];

    /// Every marker and tag of the kinds in `kinds` (the satellite's own).
    fn secrets_of(&self, kinds: &[&str]) -> Vec<String> {
        kinds
            .iter()
            .flat_map(|k| [self.case(k).marker.clone(), self.case(k).tag.clone()])
            .collect()
    }
}

/// Bring up a personal satellite `host` on `primary`: sharing `setting`, with
/// `phi_repos_exempt = exempt`, and (one turn done on the ordinary one, so its
/// activity counters exist):
///
/// * `ordinary`: unmarked, `/code/blog`;
/// * `work`: marked with a work item;
/// * `shell`: marked as a remote shell;
/// * `unreasoned`: marked with no recorded reason;
/// * `kept`: unmarked but kept on the Mac;
/// * `withheld`: work-item marked and kept on the Mac (explicitly withheld);
/// * `restricted`: carries a Restricted mark;
/// * `phi`: in `referral-monitor`, which is never exempted here;
/// * `exempt`: in `admin-portal`, which `exempt` may name;
///
/// and four built-in focuses.
async fn satellite_with(
    primary: &Rig,
    host: &str,
    setting: SharingSetting,
    exempt: &[&str],
) -> Satellite {
    let exempt: Vec<String> = exempt.iter().map(|s| s.to_string()).collect();
    let phi = nostromo::config::resolve_phi_repos(&[], &exempt)
        .expect("a valid exemption")
        .repos;
    let sat = join_with_phi(primary, host, Egress::Personal, phi).await;
    let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    sat.configure_sharing(setting);
    let kinds: [(&'static str, &str); 9] = [
        ("ordinary", "/code/blog"),
        ("work", "/code/other"),
        ("shell", "/code/other"),
        ("unreasoned", "/code/other"),
        ("kept", "/code/other"),
        ("withheld", "/code/other"),
        ("restricted", "/code/other"),
        ("phi", "/code/referral-monitor"),
        ("exempt", "/code/admin-portal"),
    ];
    let mut cases = Vec::new();
    let mut metas = Vec::new();
    for (kind, project) in kinds {
        let marker = canary(&format!("{}{}", kind.to_uppercase(), host.to_uppercase()));
        let tag = format!("{kind}-{marker}");
        start_session(&sat, &tag, &format!("view {marker}"));
        metas.push(session_meta(&tag, &marker, project));
        match kind {
            "work" => sat.tags().mark_tag_for(&tag, work_item_now()),
            "shell" => sat.tags().mark_tag_for(&tag, remote_shell_now()),
            "unreasoned" => sat.tags().mark_tag_for(
                &tag,
                MarkReason::new(MarkCode::NoReasonRecorded, Utc::now()),
            ),
            "restricted" => sat
                .tags()
                .mark_tag_for(&tag, MarkReason::new(MarkCode::Restricted, Utc::now())),
            "withheld" => {
                sat.tags().mark_tag_for(&tag, work_item_now());
                sat.tags().keep_session(&tag).expect("kept");
            }
            "kept" => sat.tags().keep_session(&tag).expect("kept"),
            _ => {}
        }
        cases.push(Case { kind, tag, marker });
    }
    {
        let mut mgr = sat.session_mgr.lock().unwrap();
        for (tag, _) in BUILT_INS.iter().take(4) {
            mgr.spawn_program_for_test(tag, "/bin/sleep".into(), vec!["30".into()])
                .unwrap_or_else(|e| panic!("stand-in for {tag}: {e}"));
            metas.push(builtin(tag, tag));
        }
        mgr.set_focus_registry(metas.clone());
    }
    let ordinary = cases[0].tag.clone();
    let mut driver = Rig::unix_at(&sat.socket, vec![]).await;
    driver
        .send(&ClientMsg::SessionAttach {
            tag: ordinary.clone(),
            host: None,
            approval_cards: false,
        })
        .await;
    driver.sync().await;
    let path = sat.tmp.path().join("turn.jsonl");
    std::fs::write(&path, format!("{}\n", text_line("a turn"))).unwrap();
    driver
        .send(&ClientMsg::SessionSend {
            tag: ordinary,
            text: format!("TRANSCRIPT:{} ", path.display()),
            images: Vec::new(),
            client_ref: None,
        })
        .await;
    driver
        .next_matching("the turn to end", is_turn_completed)
        .await;
    driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: metas,
        })
        .await;
    driver.sync().await;
    Satellite {
        host: host.to_string(),
        sat,
        _sessions: sessions,
        cases,
        _driver: driver,
    }
}

/// A paired phone on `primary`, at View or at Act.
async fn paired_phone(primary: &Rig, act: bool) -> Conn {
    let token = if act {
        watch::act_phone(primary, "Phone").minted.token
    } else {
        primary.mint_device("Phone").token
    };
    let mut phone = primary.device(&token, &[], vec![]).await;
    phone.take_all();
    phone
}

/// The session list `host` answers, stamped with that host.
async fn session_rows(phone: &mut Conn, host: &str) -> Vec<nostromo::ipc::protocol::SessionInfo> {
    match within_answer(phone, host).await {
        ServerMsg::SessionListResp {
            sessions,
            host: stamped,
        } => {
            assert_eq!(stamped.as_deref(), Some(host), "stamped with its host");
            sessions
        }
        other => panic!("not a list: {other:?}"),
    }
}

fn sorted_tags(rows: &[nostromo::ipc::protocol::SessionInfo]) -> Vec<String> {
    let mut tags: Vec<String> = rows.iter().map(|r| r.tag.clone()).collect();
    tags.sort();
    tags
}

/// Frames `frames` of the phone name none of `secrets`, and no built-in focus
/// or session in any list frame.
fn assert_frames_clean(frames: &[String], secrets: &[String]) {
    for secret in secrets {
        assert_clean("the paired device", frames, &[secret]);
    }
    for v in raw_json(frames) {
        if matches!(
            v["type"].as_str(),
            Some("session_list_resp" | "focus_list_resp" | "focus_registry_updated")
        ) {
            for (built_in, _) in BUILT_INS.iter().take(4) {
                assert!(!names_tag(&v, built_in), "{built_in} in {v}");
            }
        }
    }
}

/// Ask `sat` for its list and check the rows against the rules, then settle
/// and check every frame the phone has been sent.
async fn assert_list_matches_rules(
    phone: &mut Conn,
    sat: &Satellite,
    setting: SharingSetting,
    exempt: bool,
) {
    let shared = Satellite::shared_kinds(setting, exempt);
    let rows = session_rows(phone, &sat.host).await;
    assert_eq!(
        sorted_tags(&rows),
        sat.tags_of(&shared),
        "exactly the shared kinds {shared:?} on {}: {rows:?}",
        sat.host
    );
    for row in &rows {
        let case = sat.cases.iter().find(|c| c.tag == row.tag).unwrap();
        assert_eq!(row.view_name, format!("view {}", case.marker));
        assert!(
            row.agent_turns.is_some()
                && row.agent_messages.is_some()
                && row.agent_problems.is_some()
                && row.activity_epoch.is_some(),
            "the activity fields are present on {}: {row:?}",
            case.kind
        );
    }
    let mut withheld: Vec<&str> = Satellite::NEVER.to_vec();
    for k in ["shell", "unreasoned", "exempt"] {
        if !shared.contains(&k) {
            withheld.push(k);
        }
    }
    phone
        .send(&ClientMsg::FocusList {
            host: Some(sat.host.clone()),
        })
        .await;
    phone
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    phone.sync().await;
    assert_frames_clean(&phone.raw, &sat.secrets_of(&withheld));
}

async fn operator_configuration(act: bool) {
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", operator_setting(), &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, act).await;
    assert_list_matches_rules(&mut phone, &kobe, operator_setting(), true).await;
    // The control: the shared kinds really were shown (so the absence of the
    // others is the rules' doing).
    for kind in ["ordinary", "work", "shell", "unreasoned", "exempt"] {
        assert!(
            phone
                .raw
                .iter()
                .any(|f| f.contains(&kobe.case(kind).marker)),
            "control: {kind} was shown"
        );
    }
}

#[tokio::test]
async fn with_sharing_on_a_view_device_gets_the_shared_rows_and_not_one_withheld_row() {
    operator_configuration(false).await;
}

#[tokio::test]
async fn with_sharing_on_an_act_device_gets_the_shared_rows_and_not_one_withheld_row() {
    operator_configuration(true).await;
}

#[tokio::test]
async fn with_sharing_on_and_the_remote_shell_flag_off_only_the_remote_shell_row_is_withheld() {
    let setting = SharingSetting {
        also_share_remote_shell_sessions: false,
        ..operator_setting()
    };
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", setting, &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, false).await;
    assert_list_matches_rules(&mut phone, &kobe, setting, true).await;
    assert!(phone
        .raw
        .iter()
        .any(|f| f.contains(&kobe.case("unreasoned").marker)));
}

#[tokio::test]
async fn with_sharing_on_and_the_unreasoned_flag_off_only_the_unreasoned_row_is_withheld() {
    let setting = SharingSetting {
        also_share_unreasoned_marks: false,
        ..operator_setting()
    };
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", setting, &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, false).await;
    assert_list_matches_rules(&mut phone, &kobe, setting, true).await;
    assert!(phone
        .raw
        .iter()
        .any(|f| f.contains(&kobe.case("shell").marker)));
}

#[tokio::test]
async fn a_protected_repo_that_is_exempted_is_listed_and_one_that_is_not_is_withheld() {
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", operator_setting(), &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, false).await;
    let rows = session_rows(&mut phone, "kobe").await;
    let tags = sorted_tags(&rows);
    assert!(
        tags.contains(&kobe.case("exempt").tag),
        "exempted: {tags:?}"
    );
    assert!(
        !tags.contains(&kobe.case("phi").tag),
        "not exempted: {tags:?}"
    );
    phone.sync().await;
    assert_frames_clean(&phone.raw, &kobe.secrets_of(&["phi"]));
}

#[tokio::test]
async fn without_an_exemption_both_protected_repos_are_withheld_with_sharing_on() {
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", operator_setting(), &[]).await;
    let mut phone = paired_phone(&primary, false).await;
    assert_list_matches_rules(&mut phone, &kobe, operator_setting(), false).await;
}

/// A session shared at the first request and withheld at the second is gone
/// from the second reply and from every frame after it.
async fn a_change_between_two_requests(kind: &str, withhold: impl Fn(&Satellite, &str)) {
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", operator_setting(), &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, false).await;
    let target = kobe.case(kind);
    let first = sorted_tags(&session_rows(&mut phone, "kobe").await);
    assert!(
        first.contains(&target.tag),
        "{kind} shared at first: {first:?}"
    );

    withhold(&kobe, &target.tag);
    let from = phone.raw.len();
    let second = session_rows(&mut phone, "kobe").await;
    assert!(
        !sorted_tags(&second).contains(&target.tag),
        "{kind} still listed: {second:?}"
    );
    let rest: Vec<&str> = ["ordinary", "work", "shell", "unreasoned", "exempt"]
        .into_iter()
        .filter(|k| *k != kind)
        .collect();
    assert_eq!(
        sorted_tags(&second),
        kobe.tags_of(&rest),
        "only {kind} left"
    );
    // A satellite's published frames (its registry among them) leave paced, 40
    // a second, and its routed replies are not paced, so a registry it filtered
    // before the change can reach the phone after the second reply: sent before
    // the change, read after it. The change makes the satellite publish its
    // registry again. The first registry of kobe's that lists the rest and no
    // longer names the session was filtered after the change, and every frame
    // published before it has arrived by then (one queue, in order): from that
    // frame on, nothing may name the session. Before it, a routed reply may not
    // either, and nothing may name a kind that is never shared.
    let rest_tags = kobe.tags_of(&rest);
    let is_settled = |v: &Value| {
        v["type"] == "focus_registry_updated"
            && v["host"] == "kobe"
            && !names_tag(v, &target.tag)
            && rest_tags.iter().all(|t| names_tag(v, t))
    };
    phone
        .next_matching("kobe's registry published after the change", |m| {
            is_settled(&serde_json::to_value(m).unwrap())
        })
        .await;
    let settled = from
        + raw_json(&phone.raw[from..])
            .iter()
            .position(is_settled)
            .expect("the registry just read is in the raw record");
    assert_frames_clean(
        &phone.raw[from..settled],
        &kobe.secrets_of(&Satellite::NEVER),
    );
    let replies: Vec<String> = phone.raw[from..settled]
        .iter()
        .filter(|f| {
            let v: Value = serde_json::from_str(f).unwrap();
            matches!(
                v["type"].as_str(),
                Some("session_list_resp" | "focus_list_resp")
            )
        })
        .cloned()
        .collect();
    assert_frames_clean(&replies, &[target.marker.clone(), target.tag.clone()]);
    // Everything the phone is sent afterwards, a focus list and a ping later.
    phone
        .send(&ClientMsg::FocusList {
            host: Some("kobe".into()),
        })
        .await;
    phone
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    phone.sync().await;
    let after: Vec<String> = phone.raw[settled..].to_vec();
    assert_frames_clean(&after, &[target.marker.clone(), target.tag.clone()]);
}

#[tokio::test]
async fn a_session_kept_on_the_mac_between_two_requests_is_gone_from_the_second_reply_and_after() {
    a_change_between_two_requests("work", |sat, tag| {
        sat.sat.tags().keep_session(tag).expect("kept");
    })
    .await;
}

#[tokio::test]
async fn a_session_marked_restricted_between_two_requests_is_gone_from_the_second_reply_and_after()
{
    a_change_between_two_requests("shell", |sat, tag| {
        sat.sat
            .tags()
            .mark_tag_for(tag, MarkReason::new(MarkCode::Restricted, Utc::now()));
    })
    .await;
}

#[tokio::test]
async fn two_personal_satellites_asked_at_once_each_answer_with_only_their_own_rows() {
    let primary = Rig::with_sessions().await;
    let kobe = satellite_with(&primary, "kobe", operator_setting(), &["admin-portal"]).await;
    let osaka = satellite_with(&primary, "osaka", operator_setting(), &["admin-portal"]).await;
    let mut phone = paired_phone(&primary, false).await;
    for host in ["kobe", "osaka"] {
        phone
            .send(&ClientMsg::SessionList {
                host: Some(host.into()),
            })
            .await;
    }
    let shared = Satellite::shared_kinds(operator_setting(), true);
    for (sat, other) in [(&kobe, &osaka), (&osaka, &kobe)] {
        let host = sat.host.clone();
        let answer = phone
            .next_matching("a host's answer", move |m| {
                matches!(m, ServerMsg::SessionListResp { host: h, .. } if h.as_deref() == Some(host.as_str()))
            })
            .await;
        let ServerMsg::SessionListResp { sessions, host } = answer else {
            unreachable!()
        };
        assert_eq!(host.as_deref(), Some(sat.host.as_str()));
        assert_eq!(sorted_tags(&sessions), sat.tags_of(&shared));
        // Not one marker or tag of the other satellite, shared or not.
        let all: Vec<&str> = other.cases.iter().map(|c| c.kind).collect();
        for s in &sessions {
            for secret in other.secrets_of(&all) {
                assert!(
                    !format!("{s:?}").contains(&secret),
                    "{} carries {secret}",
                    sat.host
                );
            }
        }
    }
    phone.sync().await;
    for sat in [&kobe, &osaka] {
        assert_frames_clean(&phone.raw, &sat.secrets_of(&Satellite::NEVER));
    }
}
