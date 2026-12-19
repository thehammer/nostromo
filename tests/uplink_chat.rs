//! Read-only focus chat, slice 1: a paired device attaches to a focus on a
//! satellite through the primary, from outside the daemon.
//!
//! Real servers in one runtime: a primary (the ws rig: Unix socket, WebSocket
//! listener, device registry in a tempdir), a satellite (its own Unix socket and
//! `bind_uplink`) running a hermetic fake `claude` (`TRANSCRIPT:<file>` replays
//! stream-json lines the test wrote), and a paired device on the primary's
//! WebSocket. Plus two hand-written peers for what a real one never does: a
//! primary that sends a satellite a request directly, and a satellite that
//! publishes and answers what it should not.
//!
//! * what the device is shown: redacted, capped, host-stamped transcript, live;
//! * what it is refused, as a typed `session_attach_refused` that carries no
//!   text: a sensitive or PHI focus, a host that shares no transcripts, a focus
//!   that turns sensitive while attached;
//! * what never happens: a work host asked for a transcript, a satellite
//!   publishing one, the primary keeping one, an attach flood going unanswered.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{
    AttachRefusal, ClientMsg, HostUnavailableReason, ServerMsg, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::router::Routed;
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
const AWS: &str = "AKIAQ3EGRKDZW4XVNP5T";
const READ_PATH: &str = "/Users/x/code/blog/src/a.rs";
const KB: usize = 1024;

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

// ── a satellite ───────────────────────────────────────────────────────────────

struct Sat {
    /// Kept alive: dropping the server stops the satellite.
    _server: Server,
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

/// The satellite's resolved PHI repo list when nothing is exempted.
fn default_phi() -> Vec<String> {
    vec!["admin-portal".into(), "referral-monitor".into()]
}

fn start(url: String, token: &str, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    start_with_phi(url, token, name, egress, share_transcripts, default_phi())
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
        _server: server,
        socket,
        session_mgr,
        tmp,
    }
}

/// Enrol `name` on the primary and start a satellite dialing it.
async fn join(primary: &Rig, name: &str, egress: Egress, share_transcripts: bool) -> Sat {
    join_with_phi(primary, name, egress, share_transcripts, default_phi()).await
}

async fn join_with_phi(
    primary: &Rig,
    name: &str,
    egress: Egress,
    share_transcripts: bool,
    phi_repos: Vec<String>,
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
    let sat = start_with_phi(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        share_transcripts,
        phi_repos,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    sat
}

fn focus_json(tag: &str, path: &str) -> nostromo::ipc::protocol::FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": "x", "agent_name": "cody", "is_built_in": false,
        "project_path": path,
    }))
    .unwrap()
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

/// No routed attach opens a peer on the satellite for `window`.
async fn assert_no_uplink_peer_for(sat: &Sat, window: Duration) {
    let end = Instant::now() + window;
    while Instant::now() < end {
        let peers = uplink_peers(sat);
        assert!(peers.is_empty(), "a routed peer was opened: {peers:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ── the satellite's session: a fake `claude` replaying a transcript ───────────

/// Ends the satellite's sessions and forgets the fake `claude` when the test
/// ends, however it ends (the primary rig's exclusive environment lock is still
/// held then: it is declared after this in [`World`], so it drops later).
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

/// A session of the hermetic fake `claude` under `cody-1` on the satellite.
fn start_fake_session_on(sat: &Sat) {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = sat.tmp.path().join("fake");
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

const STAMP: &str = "2026-11-28T12:00:00.000Z";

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

/// A prompt the CLI echoes back: it opens a turn.
fn prompt_line(text: &str) -> Value {
    json!({
        "type": "user", "isReplay": true,
        "message": {"role": "user", "content": text},
        "parent_tool_use_id": null, "session_id": "fake-session", "uuid": uid(),
        "timestamp": STAMP,
    })
}

/// Plain filler text of about `bytes` bytes (no secret in sight).
fn filler(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 64);
    let mut n = 0;
    while out.len() < bytes {
        out.push_str(&format!("lorem ipsum dolor sit amet, line {n:06}\n"));
        n += 1;
    }
    out
}

// ── the world: primary, personal satellite with a session, a phone ───────────

/// Fields drop in this order: the connections, the satellite's sessions (and the
/// fake `claude` environment), the satellite, and last the primary rig, whose
/// exclusive environment lock must outlive them all.
struct World {
    phone: Conn,
    driver: Conn,
    _sessions: SatelliteSessions,
    sat: Sat,
    primary: Rig,
}

async fn world(share_transcripts: bool, focuses: Vec<nostromo::ipc::protocol::FocusMeta>) -> World {
    world_with_phi(share_transcripts, focuses, default_phi()).await
}

async fn world_with_phi(
    share_transcripts: bool,
    focuses: Vec<nostromo::ipc::protocol::FocusMeta>,
    phi_repos: Vec<String>,
) -> World {
    let primary = Rig::with_sessions().await;
    let sat = join_with_phi(
        &primary,
        "sat",
        Egress::Personal,
        share_transcripts,
        phi_repos,
    )
    .await;
    let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    start_fake_session_on(&sat);
    sat.session_mgr.lock().unwrap().set_focus_registry(focuses);
    // A local client on the satellite drives the session (it types messages).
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
    // What the connection was told while it connected is not what a test asks about.
    phone.take_all();
    World {
        phone,
        driver,
        _sessions: sessions,
        sat,
        primary,
    }
}

async fn default_world() -> World {
    // `share_transcripts` as `[uplink]` has it when the key is absent.
    world(
        UplinkConfig::default().share_transcripts,
        vec![focus_json("cody-1", "/code/blog")],
    )
    .await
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

impl World {
    /// Write `lines` where the fake `claude` can read them.
    fn transcript(&self, name: &str, lines: &[Value]) -> PathBuf {
        let path = self.sat.tmp.path().join(format!("{name}.jsonl"));
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, body).unwrap();
        path
    }

    /// The session replays `file` and the turn ends.
    async fn play(&mut self, file: &Path, rest: &str) {
        self.driver.send(&cue(file, rest)).await;
        self.driver
            .next_matching("the replayed turn to end", is_turn_completed)
            .await;
    }

    /// The tags the phone is told the satellite publishes (the primary learns
    /// them from the same answer).
    async fn list_focuses(&mut self) -> Vec<String> {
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
                focuses.into_iter().map(|f| f.tag).collect()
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
}

fn is_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionAttachRefused { .. })
}

fn assert_refusal(m: ServerMsg, tag: &str, reason: AttachRefusal) {
    match m {
        ServerMsg::SessionAttachRefused {
            tag: t,
            host,
            reason: r,
            ..
        } => assert_eq!(
            (t.as_str(), host.as_deref(), r),
            (tag, Some("sat"), reason),
            "the refusal names the tag the device asked for, the host and a typed reason"
        ),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Nothing arrives for `window`, then a sync (a Ping answered by a Pong) shows
/// what did: the phone's frames of that time.
async fn quiet_then_sync(conn: &mut Conn, window: Duration) -> Vec<ServerMsg> {
    tokio::time::sleep(window).await;
    conn.sync().await;
    conn.take_all()
}

// ── what a frame may not carry ────────────────────────────────────────────────

fn assert_no_secrets(raw: &[String]) {
    let all = raw.join("\n");
    for needle in [
        "ghp_",
        "a1B2c3D4e5F6",
        "hunter2",
        "AKIA",
        "Q3EGRKDZW4XVNP5T",
    ] {
        assert!(!all.contains(needle), "{needle:?} reached the device");
    }
    let mut rest = all.as_str();
    while let Some(at) = rest.find("password=") {
        rest = &rest[at + "password=".len()..];
        assert!(
            rest.starts_with("[redacted"),
            "a password value reached the device: password={}",
            &rest[..rest.len().min(24)]
        );
    }
}

fn blocks_of(turns: &[Turn]) -> Vec<&TurnBlock> {
    turns.iter().flat_map(|t| t.blocks.iter()).collect()
}

fn raw_frames_of_type(conn: &Conn, ty: &str) -> Vec<String> {
    conn.raw
        .iter()
        .filter(|r| serde_json::from_str::<Value>(r).is_ok_and(|v| v["type"] == ty))
        .cloned()
        .collect()
}

// ── 1. the transcript a device is shown ───────────────────────────────────────

#[tokio::test]
async fn a_personal_satellites_focus_streams_a_chat_safe_transcript_to_a_paired_device() {
    let mut w = default_world().await;
    let big = format!(
        "scan {AWS}\npassword=hunter2xyz\n{}TAIL-MARKER",
        filler(300 * KB)
    );
    let file = w.transcript(
        "one",
        &[
            text_line(&format!("I found the deploy key {GH} in the env file.")),
            tool_line(
                "toolu_b1",
                "Bash",
                json!({"command": "deploy --password hunter2", "description": "deploy"}),
            ),
            result_line("toolu_b1", &big, false),
            tool_line("toolu_b2", "Bash", json!({"command": "echo ok"})),
            result_line("toolu_b2", "HEAD-MARKER ok", false),
            tool_line("toolu_r1", "Read", json!({"file_path": READ_PATH})),
            result_line("toolu_r1", "fn main() {}", false),
            text_line("All done."),
        ],
    );
    w.play(&file, &format!("deploy with {GH}")).await;

    w.list_focuses().await;
    w.attach("cody-1").await;
    let (tag, turns, host) = match w
        .phone
        .next_matching("the snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await
    {
        ServerMsg::SessionTurns { tag, turns, host } => (tag, turns, host),
        _ => unreachable!(),
    };
    assert_eq!(tag, "cody-1");
    assert_eq!(
        host.as_deref(),
        Some("sat"),
        "the frame says which satellite it came from"
    );

    let blocks = blocks_of(&turns);
    let results: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            TurnBlock::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    let big_result = results
        .iter()
        .find(|c| c.contains("lorem ipsum"))
        .expect("the big tool result is shown (cut)");
    assert!(
        big_result.len() <= 16 * KB,
        "a tool result is capped at 16 KiB, got {}",
        big_result.len()
    );
    assert!(
        big_result.ends_with("[truncated, full output on sat]"),
        "a cut result says where the rest is: ...{}",
        &big_result[big_result.len().saturating_sub(60)..]
    );
    assert!(!big_result.contains("TAIL-MARKER"));
    assert!(
        results.contains(&"HEAD-MARKER ok"),
        "a short result arrives whole: {results:?}"
    );
    let target = blocks
        .iter()
        .find_map(|b| match b {
            TurnBlock::ToolCall { target, .. } => target.as_deref().filter(|t| t.ends_with("a.rs")),
            _ => None,
        })
        .expect("the Read call is shown with its target");
    assert_eq!(target, READ_PATH, "paths are kept as the Mac shows them");

    // Streaming: a further block reaches the device within 2 s.
    let more = w.transcript("two", &[text_line(&format!("LATE-BLOCK and again {GH}"))]);
    let sent = Instant::now();
    w.driver.send(&cue(&more, "")).await;
    let delta = w
        .phone
        .next_matching("a streamed block", |m| {
            matches!(
                m,
                ServerMsg::SessionTurnDelta {
                    delta: TurnDelta::BlockAppended {
                        block: TurnBlock::Text { text, .. },
                        ..
                    },
                    ..
                } if text.contains("LATE-BLOCK")
            )
        })
        .await;
    assert!(
        sent.elapsed() < Duration::from_secs(2),
        "the delta took {:?}",
        sent.elapsed()
    );
    match delta {
        ServerMsg::SessionTurnDelta { tag, host, .. } => {
            assert_eq!((tag.as_str(), host.as_deref()), ("cody-1", Some("sat")));
        }
        _ => unreachable!(),
    }

    w.phone.sync().await;
    assert_no_secrets(&w.phone.raw);
}

// ── 2. [uplink] share_transcripts ─────────────────────────────────────────────

#[tokio::test]
async fn share_transcripts_false_refuses_and_true_allows() {
    // Off: the attach is refused, nothing is opened, nothing is sent, and the
    // other routed reads still work.
    {
        let mut w = world(false, vec![focus_json("cody-1", "/code/blog")]).await;
        let file = w.transcript("quiet", &[text_line("SHARE-MARKER")]);
        w.play(&file, "").await;
        let tags = w.list_focuses().await;
        assert_eq!(tags, ["cody-1"], "a routed FocusList still works");
        w.phone
            .send(&ClientMsg::SessionList {
                host: Some("sat".into()),
            })
            .await;
        w.phone
            .next_matching("a routed session list", |m| {
                matches!(m, ServerMsg::SessionListResp { .. })
            })
            .await;

        w.attach("cody-1").await;
        let refused = w.phone.next_matching("the refusal", is_refusal).await;
        assert_refusal(refused, "cody-1", AttachRefusal::StaysOnHost);
        assert_no_uplink_peer_for(&w.sat, Duration::from_millis(400)).await;
        let rest = quiet_then_sync(&mut w.phone, Duration::from_millis(200)).await;
        assert!(
            rest.iter().all(|m| !matches!(
                m,
                ServerMsg::SessionTurns { .. } | ServerMsg::SessionTurnDelta { .. }
            )),
            "a host that shares nothing sent a transcript: {rest:?}"
        );
        assert!(
            !w.phone.raw.join("\n").contains("SHARE-MARKER"),
            "text of the session reached the device"
        );
    }
    // On (the default): the same attach streams the transcript.
    {
        let mut w = default_world().await;
        let file = w.transcript("loud", &[text_line("SHARE-MARKER")]);
        w.play(&file, "").await;
        w.list_focuses().await;
        w.attach("cody-1").await;
        let turns = match w
            .phone
            .next_matching("the snapshot", |m| {
                matches!(m, ServerMsg::SessionTurns { .. })
            })
            .await
        {
            ServerMsg::SessionTurns { turns, .. } => turns,
            _ => unreachable!(),
        };
        assert!(
            blocks_of(&turns)
                .iter()
                .any(|b| matches!(b, TurnBlock::Text { text, .. } if text == "SHARE-MARKER")),
            "{turns:?}"
        );
    }
}

// ── 3. a work satellite ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_work_satellite_is_never_asked_for_a_transcript() {
    let primary = Rig::new().await;
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;

    // A real work satellite with a focus: it is never asked, so it opens no peer.
    let mini = join(&primary, "mini", Egress::Work, true).await;
    mini.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_json("cody-1", "/code/blog")]);
    // A crafted one, to see what the primary would send it and what it may say.
    let mut kobe = Craft::admit(&primary, "kobe", Egress::Work).await;

    for host in ["mini", "kobe"] {
        phone
            .send(&ClientMsg::SessionAttach {
                tag: "cody-1".into(),
                host: Some(host.into()),
                approval_cards: false,
            })
            .await;
        let told = phone
            .next_matching("the refusal", |m| {
                matches!(m, ServerMsg::HostUnavailable { .. })
            })
            .await;
        match told {
            ServerMsg::HostUnavailable { host: h, reason } => {
                assert_eq!(h, host);
                assert_eq!(reason, HostUnavailableReason::EgressMetadata);
            }
            _ => unreachable!(),
        }
    }
    assert_no_uplink_peer_for(&mini, Duration::from_millis(400)).await;
    kobe.listen(Duration::from_millis(300)).await;
    assert!(
        kobe.requests().is_empty(),
        "nothing was routed to a work satellite: {:?}",
        kobe.frames
    );

    // And a transcript it sends anyway is dropped on the way in.
    let dropped_before = primary.hub.router().drops.reply.load(Ordering::Relaxed);
    kobe.reply(
        "forged-id",
        &turns_frame("kobe", "cody-1", "WORK-HOST-MARKER"),
    )
    .await;
    Rig::wait_until("the forged reply to be counted", || {
        primary.hub.router().drops.reply.load(Ordering::Relaxed) > dropped_before
    })
    .await;
    let seen = quiet_then_sync(&mut phone, Duration::from_millis(200)).await;
    assert!(
        seen.iter()
            .all(|m| !matches!(m, ServerMsg::SessionTurns { .. })),
        "{seen:?}"
    );
    assert!(!phone.raw.join("\n").contains("WORK-HOST-MARKER"));
}

// ── 4. a sensitive focus ──────────────────────────────────────────────────────

#[tokio::test]
async fn a_sensitive_focus_is_refused_with_a_typed_refusal_and_no_text() {
    let mut w = world(
        true,
        vec![
            focus_json("cody-1", "/code/blog"),
            focus_json("cody-2", "/code/blog"),
        ],
    )
    .await;
    let file = w.transcript("secret-ish", &[text_line("SENSITIVE-MARKER")]);
    w.play(&file, "").await;
    let tags = w.sat.session_mgr.lock().unwrap().sensitive_tags();

    // cody-2 is sensitive before the device lists the focuses: it is published
    // under an opaque tag, so the primary refuses the attach without asking.
    tags.mark_tag("cody-2");
    let listed = w.list_focuses().await;
    assert!(listed.contains(&"cody-1".to_string()), "{listed:?}");
    assert!(
        !listed.contains(&"cody-2".to_string()),
        "a sensitive focus is not listed under its tag: {listed:?}"
    );
    // cody-1 turns sensitive after the primary learned it: only the satellite
    // can refuse this one.
    tags.mark_tag("cody-1");

    for tag in ["cody-1", "cody-2"] {
        w.attach(tag).await;
        let refused = w.phone.next_matching("the refusal", is_refusal).await;
        assert_refusal(refused, tag, AttachRefusal::StaysOnHost);
    }
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(400)).await;
    let rest = quiet_then_sync(&mut w.phone, Duration::from_millis(200)).await;
    assert!(
        rest.iter().all(|m| !matches!(
            m,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::Withheld { .. }
        )),
        "a refusal is a refusal alone (no transcript, no withheld state): {rest:?}"
    );
    assert!(!w.phone.raw.join("\n").contains("SENSITIVE-MARKER"));
}

// ── 4b. who may be sent a transcript ─────────────────────────────────────────

#[tokio::test]
async fn an_unauthenticated_tcp_peer_is_refused_a_routed_attach_but_paired_and_local_peers_get_it()
{
    let mut w = default_world().await;
    let file = w.transcript("trust", &[text_line("TRUST-MARKER hello")]);
    w.play(&file, "go").await;

    // An unauthenticated TCP peer may list the focus, and is refused its transcript.
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    tcp.send(&ClientMsg::FocusList {
        host: Some("sat".into()),
    })
    .await;
    tcp.next_matching("the focus list", |m| {
        matches!(m, ServerMsg::FocusListResp { .. })
    })
    .await;
    tcp.send(&ClientMsg::SessionAttach {
        tag: "cody-1".into(),
        host: Some("sat".into()),
        approval_cards: false,
    })
    .await;
    let refused = tcp.next_matching("the refusal", is_refusal).await;
    assert_refusal(refused, "cody-1", AttachRefusal::StaysOnHost);
    let rest = quiet_then_sync(&mut tcp, Duration::from_millis(300)).await;
    assert!(rest
        .iter()
        .all(|m| !matches!(m, ServerMsg::SessionTurns { .. })));
    assert!(!tcp.raw.join("\n").contains("TRUST-MARKER"));
    assert_eq!(
        w.primary.hub.router().outstanding(),
        0,
        "nothing was routed"
    );
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(200)).await;

    // A paired phone (its WebSocket is `Paired`) gets the transcript.
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone
        .next_matching("the paired phone's snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    assert!(w.phone.raw.join("\n").contains("TRUST-MARKER"));

    // So does a local (Unix) peer on the primary.
    let mut local = w.primary.unix(vec![], false).await;
    local
        .send(&ClientMsg::FocusList {
            host: Some("sat".into()),
        })
        .await;
    local
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    local
        .send(&ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: Some("sat".into()),
            approval_cards: false,
        })
        .await;
    local
        .next_matching("the local peer's snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
}

#[tokio::test]
async fn an_exempted_phi_repo_attaches_and_a_protected_one_is_still_refused() {
    // `admin-portal` is exempted (#566): the satellite's resolved PHI list has
    // only `referral-monitor`.
    let mut w = world_with_phi(
        true,
        vec![
            focus_json("cody-1", "/code/admin-portal-feat-x"),
            focus_json("cody-phi", "/code/referral-monitor-feat-y"),
        ],
        vec!["referral-monitor".into()],
    )
    .await;
    let file = w.transcript("exempt", &[text_line("EXEMPT-MARKER hello")]);
    w.play(&file, "go").await;

    let listed = w.list_focuses().await;
    assert_eq!(listed, ["cody-1"], "only the protected repo is withheld");
    w.attach("cody-1").await;
    w.phone
        .next_matching("the exempted repo's snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    assert!(w.phone.raw.join("\n").contains("EXEMPT-MARKER"));

    w.attach("cody-phi").await;
    let refused = w.phone.next_matching("the refusal", is_refusal).await;
    assert_refusal(refused, "cody-phi", AttachRefusal::StaysOnHost);
}

// ── 5. a PHI repo ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_phi_repo_focus_is_refused_by_the_satellite_and_by_the_primary() {
    const PHI: &str = "/code/admin-portal-feat-x";
    let mut w = world(
        true,
        vec![
            focus_json("cody-1", "/code/blog"),
            focus_json("cody-phi", PHI),
        ],
    )
    .await;

    // End to end: the satellite does not even list it, and the attach is refused.
    let listed = w.list_focuses().await;
    assert_eq!(listed, ["cody-1"], "a PHI focus is not published");
    w.attach("cody-phi").await;
    let refused = w.phone.next_matching("the refusal", is_refusal).await;
    assert_refusal(refused, "cody-phi", AttachRefusal::StaysOnHost);
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(300)).await;
    let rest = quiet_then_sync(&mut w.phone, Duration::from_millis(100)).await;
    assert!(rest
        .iter()
        .all(|m| !matches!(m, ServerMsg::SessionTurns { .. })));

    // The primary on its own: an attach for a tag the host never published is
    // refused here and never sent down.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ServerMsg>();
    let routed = w.primary.hub.router().route(
        "sat",
        ClientMsg::SessionAttach {
            tag: "cody-phi".into(),
            host: None,
            approval_cards: false,
        },
        &tx,
        "primary-only",
        Instant::now(),
    );
    assert_eq!(routed, Routed::Refused);
    assert_refusal(
        rx.try_recv().expect("the requester was told"),
        "cody-phi",
        AttachRefusal::StaysOnHost,
    );
    assert_eq!(w.primary.hub.router().outstanding(), 0, "nothing is open");
    assert_no_uplink_peer_for(&w.sat, Duration::from_millis(200)).await;
}

#[tokio::test]
async fn a_satellite_refuses_a_phi_repo_attach_by_itself_when_a_primary_sends_one() {
    let fake = fake_primary().await;
    let sat = start(
        format!("ws://127.0.0.1:{}", fake.port),
        "tok",
        "sat",
        Egress::Personal,
        true,
    );
    {
        let mut mgr = sat.session_mgr.lock().unwrap();
        mgr.set_focus_registry(vec![
            focus_json("cody-phi", "/code/admin-portal-feat-x"),
            focus_json("cody-ok", "/code/blog"),
        ]);
        mgr.spawn_program_for_test("cody-ok", "/bin/sleep".into(), vec!["30".into()])
            .expect("a stand-in session");
    }
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    fake.send(&UplinkFrame::Request {
        id: "phi-1".into(),
        device_id: None,
        replay_end: false,
        msg: ClientMsg::SessionAttach {
            tag: "cody-phi".into(),
            host: None,
            approval_cards: false,
        },
    });
    let reply = fake
        .wait_for("the refusal", |f| {
            f["uplink"] == "reply" && f["id"] == "phi-1"
        })
        .await;
    assert_eq!(
        reply["msg"],
        json!({"type": "session_attach_refused", "tag": "cody-phi", "host": "sat",
               "reason": "stays_on_host"})
    );
    assert_no_uplink_peer_for(&sat, Duration::from_millis(300)).await;

    // The same request for a shareable focus is served (a peer opens), so the
    // silence above is the PHI check and not a deaf satellite.
    fake.send(&UplinkFrame::Request {
        id: "ok-1".into(),
        device_id: None,
        replay_end: false,
        msg: ClientMsg::SessionAttach {
            tag: "cody-ok".into(),
            host: None,
            approval_cards: false,
        },
    });
    let served = fake
        .wait_for("the shareable focus's snapshot", |f| {
            f["uplink"] == "reply" && f["id"] == "ok-1"
        })
        .await;
    assert_eq!(served["msg"]["type"], "session_turns", "{served}");
    assert_eq!(uplink_peers(&sat), ["uplink:ok-1"]);
    sat.session_mgr.lock().unwrap().kill_all_on_shutdown();
}

// ── 6. a focus that turns sensitive while attached ────────────────────────────

#[tokio::test]
async fn a_focus_that_turns_sensitive_mid_attach_stops_within_2_s() {
    let mut w = default_world().await;
    let file = w.transcript("before", &[text_line("BEFORE-MARKER")]);
    w.play(&file, "").await;
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone
        .next_matching("the snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    assert_eq!(uplink_peers(&w.sat).len(), 1, "the attach is live");

    // The session is idle. The focus becomes sensitive.
    let marked = Instant::now();
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag("cody-1");
    let refused = w.phone.next_matching("the refusal", is_refusal).await;
    assert!(
        marked.elapsed() < Duration::from_secs(2),
        "an idle attach took {:?} to end",
        marked.elapsed()
    );
    assert_refusal(refused, "cody-1", AttachRefusal::StaysOnHost);

    // Nothing more of the session reaches the device, however it is driven.
    let after = w.transcript("after", &[text_line("AFTER-MARKER")]);
    w.driver.send(&cue(&after, "")).await;
    w.driver
        .next_matching("the second turn to end", is_turn_completed)
        .await;
    let rest = quiet_then_sync(&mut w.phone, Duration::from_millis(300)).await;
    assert!(
        rest.iter().all(|m| !matches!(
            m,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::SessionTurnOrigin { .. }
        )),
        "a transcript frame followed the refusal: {rest:?}"
    );
    assert!(!w.phone.raw.join("\n").contains("AFTER-MARKER"));
}

// ── 7. caps, end to end ───────────────────────────────────────────────────────

#[tokio::test]
async fn caps_hold_end_to_end() {
    let mut w = default_world().await;
    // 30 turns of two ~90 KiB tool results each: about 5.4 MiB in all.
    let mut lines = Vec::new();
    for i in 0..30 {
        lines.push(prompt_line(&format!("prompt-{i:02}")));
        for k in 0..2 {
            let id = format!("toolu_{i:02}_{k}");
            lines.push(tool_line(
                &id,
                "Bash",
                json!({"command": format!("run {i} {k}")}),
            ));
            lines.push(result_line(&id, &filler(90 * KB), false));
        }
        lines.push(text_line(&format!("answer-{i:02}")));
    }
    let file = w.transcript("big", &lines);
    w.play(&file, "").await;

    w.list_focuses().await;
    w.attach("cody-1").await;
    let turns = match w
        .phone
        .next_matching("the snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await
    {
        ServerMsg::SessionTurns { turns, .. } => turns,
        _ => unreachable!(),
    };
    let frames = raw_frames_of_type(&w.phone, "session_turns");
    assert_eq!(frames.len(), 1, "one snapshot frame");
    assert!(
        frames[0].len() <= 512 * KB,
        "the snapshot is {} bytes of JSON",
        frames[0].len()
    );
    assert!(
        frames[0].len() < nostromo::ipc::protocol::MAX_FRAME_LEN,
        "and so a frame the codec carries"
    );
    assert!(turns.len() <= 20, "{} turns", turns.len());
    assert!(!turns.is_empty());
    let newest = turns.last().unwrap();
    assert!(
        blocks_of(std::slice::from_ref(newest))
            .iter()
            .any(|b| matches!(b, TurnBlock::Text { text, .. } if text == "answer-29")),
        "the newest turn is the one kept: {:?}",
        newest.user_input
    );
    assert!(
        turns.iter().all(|t| t.user_input != "prompt-00"),
        "the oldest turns are the ones left out"
    );
    for b in blocks_of(&turns) {
        if let TurnBlock::ToolResult { content, .. } = b {
            assert!(
                content.len() <= 16 * KB,
                "a result of {} bytes",
                content.len()
            );
        }
    }
}

// ── 8. the primary keeps no transcript ────────────────────────────────────────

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

fn every_topic() -> Vec<Topic> {
    vec![
        Topic::Activity,
        Topic::MotherJobs,
        Topic::MotherStatusline,
        Topic::Focuses,
        Topic::MotherPeek,
        Topic::Perri,
        Topic::Fred,
        Topic::Teri,
        Topic::Work,
        Topic::Layout,
        Topic::Decision,
        Topic::Model,
        Topic::Terminal,
        Topic::AuthoredPrs,
    ]
}

#[tokio::test]
async fn the_primary_keeps_no_transcript() {
    const MARKER: &str = "PRIMARY-MUST-NOT-KEEP-4f9c2a";
    let mut w = default_world().await;
    // Subscribers that were there while the transcript flowed.
    let mut watcher = w.primary.unix(vec![], false).await;
    let file = w.transcript(
        "keep",
        &[
            text_line(&format!("{MARKER} assistant text")),
            tool_line(
                "toolu_k1",
                "Bash",
                json!({"command": format!("echo {MARKER}")}),
            ),
            result_line("toolu_k1", &format!("{MARKER} output"), false),
        ],
    );
    w.play(&file, "").await;
    w.list_focuses().await;
    w.attach("cody-1").await;
    w.phone
        .next_matching("the snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    // A live frame too.
    let more = w.transcript("keep2", &[text_line(&format!("{MARKER} later"))]);
    w.driver.send(&cue(&more, "")).await;
    w.phone
        .next_matching("a live block", |m| {
            matches!(
                m,
                ServerMsg::SessionTurnDelta {
                    delta: TurnDelta::BlockAppended { .. },
                    ..
                }
            )
        })
        .await;
    assert!(
        w.phone.raw.join("\n").contains(MARKER),
        "the device did receive the text (so the checks below mean something)"
    );

    // Nobody but the requester was sent it.
    let seen = quiet_then_sync(&mut watcher, Duration::from_millis(200)).await;
    assert!(
        seen.iter().all(|m| !matches!(
            m,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::SessionTurnOrigin { .. }
        )),
        "{seen:?}"
    );

    // A fresh subscriber that asks for everything from the start is replayed
    // no transcript frame, and no text of it.
    let mut late = w.primary.unix_raw().await;
    late.send(&Conn::hello(&[], false)).await;
    late.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    let resume = every_topic().into_iter().map(|t| (t, 0)).collect();
    late.send(&ClientMsg::Subscribe {
        topics: vec![],
        renders_decisions: false,
        renders_approvals: false,
        capabilities: vec![],
        operator_nonce: None,
        resume,
        seq_epoch: None,
    })
    .await;
    late.sync().await;
    let replayed = late.take_all();
    assert!(
        replayed.iter().all(|m| !matches!(
            m,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::SessionTurnOrigin { .. }
        )),
        "a replay held a transcript frame"
    );
    assert!(
        !late.raw.join("\n").contains(MARKER) && !watcher.raw.join("\n").contains(MARKER),
        "text of the transcript was replayed or broadcast"
    );

    // Nothing of it on the primary's disk. (HOME and the approvals directory
    // point into the rig's tempdir too, but belong to the sessions the
    // satellite runs in this same process, so they are left out.)
    let home = w.primary.tmp.path().join("home");
    let approvals = w.primary.tmp.path().join("approvals");
    let mut files = Vec::new();
    files_under(
        w.primary.tmp.path(),
        &[home.as_path(), approvals.as_path()],
        &mut files,
    );
    assert!(!files.is_empty(), "the primary's own state files exist");
    for f in files {
        let bytes = std::fs::read(&f).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(MARKER),
            "{} holds the transcript",
            f.display()
        );
    }
}

// ── 9. an attach flood ────────────────────────────────────────────────────────

#[tokio::test]
async fn attach_flooding_is_answered_busy() {
    let mut w = default_world().await;
    w.list_focuses().await;
    for _ in 0..10 {
        w.attach("cody-1").await;
    }
    w.phone.sync().await;
    let answers = w.phone.take_all();
    let busy = answers
        .iter()
        .filter(|m| {
            matches!(
                m,
                ServerMsg::HostUnavailable { host, reason: HostUnavailableReason::Busy }
                    if host == "sat"
            )
        })
        .count();
    assert!(
        busy >= 1,
        "ten attaches in a moment were all taken: {answers:?}"
    );
    assert!(
        w.phone.closed.is_none(),
        "being busy does not close the connection"
    );
    // The connection still works (sync above was a Ping answered by a Pong).
    w.phone.sync().await;
}

// ── 10. a satellite cannot publish a transcript ───────────────────────────────

#[tokio::test]
async fn a_satellite_cannot_publish_a_transcript() {
    let primary = Rig::new().await;
    let mut kobe = Craft::admit(&primary, "kobe", Egress::Personal).await;
    let mut watcher = primary.unix(vec![], false).await;
    let mut phone = primary
        .device(&primary.mint_device("Phone").token, &[], vec![])
        .await;
    let before = primary.hub.router().drops.publish.load(Ordering::Relaxed);

    let forged = [
        turns_frame("kobe", "cody-1", "PUBLISHED-MARKER"),
        serde_json::from_value::<ServerMsg>(json!({
            "type": "session_turn_delta", "tag": "cody-1", "host": "kobe",
            "delta": {"delta": "block_appended", "turn_id": "t1",
                      "block": {"kind": "text", "text": "PUBLISHED-MARKER"}},
        }))
        .unwrap(),
        serde_json::from_value::<ServerMsg>(json!({
            "type": "session_turn_origin", "tag": "cody-1", "host": "kobe", "turn_id": "t1",
            "origin": {"type": "injected_context", "kind": "skill", "title": "PUBLISHED-MARKER"},
        }))
        .unwrap(),
        ServerMsg::SessionAttachRefused {
            tag: "PUBLISHED-MARKER".into(),
            host: Some("kobe".into()),
            reason: AttachRefusal::StaysOnHost,
            kept: None,
        },
    ];
    for f in &forged {
        assert!(kobe.publish(f).await);
    }
    // An ordinary frame behind them proves the publish path was open: once it
    // arrives, anything that was going to be delivered before it has been.
    assert!(
        kobe.publish(&ServerMsg::MotherJobs {
            jobs: vec![serde_json::from_value(json!({
                "id": "0123456789abcdef", "state": "running", "title": "an ordinary job",
            }))
            .unwrap()],
            host: Some("kobe".into()),
        })
        .await
    );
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
        let seen = conn.take_all();
        assert!(
            seen.iter().all(|m| !matches!(
                m,
                ServerMsg::SessionTurns { .. }
                    | ServerMsg::SessionTurnDelta { .. }
                    | ServerMsg::SessionTurnOrigin { .. }
                    | ServerMsg::SessionAttachRefused { .. }
            )),
            "{who} was shown a published transcript frame: {seen:?}"
        );
        assert!(!conn.raw.join("\n").contains("PUBLISHED-MARKER"), "{who}");
    }
    // Nor is it replayed to a late subscriber.
    let mut late = primary.unix(vec![], false).await;
    late.sync().await;
    assert!(!late.raw.join("\n").contains("PUBLISHED-MARKER"));
}

fn turns_frame(host: &str, tag: &str, text: &str) -> ServerMsg {
    serde_json::from_value(json!({
        "type": "session_turns", "tag": tag, "host": host,
        "turns": [{"id": "t1", "user_input": "hi", "timestamp": null,
                   "blocks": [{"kind": "text", "text": text}], "is_complete": true}],
    }))
    .unwrap()
}

// ── a crafted satellite (a bare uplink socket, driven by hand) ────────────────

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Craft {
    ws: WsStream,
    frames: Vec<Value>,
}

impl Craft {
    /// Enrol `name`, dial the primary with its token, say `Hello` as that host
    /// and `Subscribe`, and wait to be admitted.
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

    async fn reply(&mut self, id: &str, msg: &ServerMsg) {
        let frame = json!({"uplink": "reply", "id": id, "msg": msg});
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .unwrap();
    }

    /// Read for `window`, keeping what arrives.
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

    /// Every routed request the primary sent down.
    fn requests(&self) -> Vec<Value> {
        self.frames
            .iter()
            .filter(|f| f["uplink"] == "request")
            .cloned()
            .collect()
    }
}

// ── a crafted primary (a bare WebSocket server standing in for one) ───────────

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
}
