//! The audience matrix of offered commands: an offer's text (and its note) is
//! shown to the operator connection that declared `command_offers_ui` and to
//! no one else. Perri fixup, item 6; modelled on `tests/run_command_privacy.rs`.
//!
//! One command and one note each carry a unique marker. The offer is made the
//! way an agent makes it (the MCP tool, over the daemon's own terminal manager)
//! and bound the way a session binds it (the focus's own stdout shows the call),
//! so it is a live offer in a `command_offers` frame, while all of these are
//! attached at once or arrive later:
//!
//! 1. the operator app that declared `command_offers_ui` (and `run_command_ui`):
//!    the only connection that may see the markers, with a second such app that
//!    connects after the offer (sent it on connect);
//! 2. a verified app that declared `run_command_ui` only;
//! 3. a plain local peer, and a local peer that merely claims to be the app and
//!    to show offers;
//! 4. a TCP peer, one attached before and one after;
//! 5. a paired phone over the WebSocket listener, attached before, after, and
//!    one that resumes every topic from sequence 0 (the broadcast replay ring);
//! 6. a plain local peer that attaches after the offer (the attach snapshot) and
//!    one that resumes every topic from sequence 0;
//! 7. a subscriber on the daemon's broadcast channel;
//! 8. a satellite uplink, both directions, and the primary's ingest, through
//!    the daemon's own gates (see below);
//! 9. a TRACE-level capture of every log line;
//! 10. the audit file.
//!
//! No rig in `tests/support` stands up a live satellite (the one that exists
//! is private to `tests/uplink_roundtrip.rs`), so the satellite is covered at
//! the gates every frame to or from one passes: `Forwarder::publish` and
//! `republish` (what a satellite sends the primary), `ingest_from_satellite`
//! (what the primary admits from it) and `outbound` for every satellite trust
//! (what the primary writes to it), all fed the very frame the app was sent.
//!
//! Each `#[test]` re-runs the scenario and asserts one slice, so a failure
//! names the channel that leaked. The marker is never run, so no run frame
//! (which a run-only viewer may legitimately see) muddies the matrix.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer::{may_receive, outbound, PeerTrust, SensitiveTags};
use nostromo::ipc::protocol::{
    ClientMsg, CommandOfferWire, OfferState, ServerMsg, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::router::{ingest_from_satellite, SatelliteRecord};
use nostromo::ipc::uplink::Forwarder;
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use nostromo::terminal::offers::OfferRegistry;
use nostromo::terminal::TerminalAgentApi;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::broadcast::error::TryRecvError;

#[path = "support/run_rig.rs"]
mod rig;
#[path = "support/ws_rig.rs"]
mod ws;
use rig::*;

const TOOL: &str = "nostromo.offer_command";
const OFFERS_UI: &str = "command_offers_ui";

/// Every topic a client can name, to resume each from sequence 0.
fn all_topics() -> Vec<Topic> {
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
        Topic::Devices,
    ]
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_offers_frame(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::CommandOffers { .. })
}

fn resume_everything() -> std::collections::BTreeMap<Topic, u64> {
    all_topics().into_iter().map(|t| (t, 0)).collect()
}

fn subscribe_resuming() -> ClientMsg {
    ClientMsg::Subscribe {
        topics: vec![],
        renders_decisions: false,
        renders_approvals: false,
        capabilities: vec![],
        operator_nonce: None,
        resume: resume_everything(),
        seq_epoch: None,
    }
}

/// The daemon, the MCP side over the same terminal manager, and the offer
/// registry's clock (the glue `tests/offer_command.rs` has, kept small).
struct Env {
    d: Daemon,
    state: McpSharedState,
    offers: Arc<OfferRegistry>,
    clock: Arc<Mutex<DateTime<Utc>>>,
}

impl Env {
    async fn start(peers: &[Peer]) -> Env {
        let d = Daemon::start_with(
            peers,
            Opts {
                ws: true,
                ..Opts::default()
            },
        )
        .await;
        let offers = d.terminals.lock().unwrap().offers();
        let clock = Arc::new(Mutex::new(Utc::now()));
        let c = Arc::clone(&clock);
        offers.set_clock(move || *c.lock().unwrap());
        let state = McpSharedState::for_daemon(DaemonMcpBackend {
            pane_registry: Arc::clone(&d.panes),
            session_mgr: Arc::clone(&d.session_mgr),
            broadcast_tx: d.server.tx.clone(),
            perri: PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(Default::default())),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: TerminalAgentApi::new(Arc::clone(&d.terminals)),
            pane_policy: Default::default(),
            visuals: Default::default(),
        });
        Env {
            d,
            state,
            offers,
            clock,
        }
    }

    fn now(&self) -> DateTime<Utc> {
        *self.clock.lock().unwrap()
    }

    /// The operator app, showing offers (and, as the real one, able to run them).
    async fn app(&self) -> Unix {
        let c = self
            .d
            .unix(vec![], Some("mac_app"), &[RUN_UI, OFFERS_UI])
            .await;
        assert!(c.nonce.is_some(), "harness: expected the verified app");
        c
    }

    async fn tcp_claiming_offers(&self) -> Tcp {
        let stream = TcpStream::connect(("127.0.0.1", self.d.tcp_port))
            .await
            .expect("tcp connect");
        Client::handshake(stream, Some("mac_app"), vec![], &[RUN_UI, OFFERS_UI]).await
    }

    async fn call(&self, tag: &str, args: Value) -> Value {
        match dispatch(TOOL, Some(&args), &self.state, Some(tag)).await {
            ToolResult::Ok(content) => {
                let text = content[0]["text"].as_str().expect("a text block");
                serde_json::from_str(text).expect("the block is JSON")
            }
            _ => panic!("the tool did not answer with content"),
        }
    }
}

fn paired_token(d: &Daemon, name: &str) -> String {
    d.registry
        .as_ref()
        .expect("a daemon with a WebSocket listener")
        .redeem(name, DeviceKind::Iphone, None, None)
        .expect("mint a device")
        .token
}

async fn connect_paired(d: &Daemon, name: &str) -> ws::Conn {
    let token = paired_token(d, name);
    let mut conn = ws::Conn::ws(d.ws_port.unwrap(), Some(&token)).await;
    conn.handshake(&[], vec![], false).await;
    conn
}

/// A paired phone that, after its Welcome, resumes every topic from 0.
async fn resuming_paired(d: &Daemon, name: &str) -> ws::Conn {
    let token = paired_token(d, name);
    let mut conn = ws::Conn::ws(d.ws_port.unwrap(), Some(&token)).await;
    conn.send(&ws::Conn::hello(&[], false)).await;
    conn.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    conn.send(&subscribe_resuming()).await;
    conn.sync().await;
    conn
}

/// A plain local process that, after its Welcome, resumes every topic from 0.
async fn resuming_unix(d: &Daemon) -> Unix {
    let stream = UnixStream::connect(&d.socket_path)
        .await
        .expect("unix connect");
    let mut c: Unix = Client::new(stream);
    c.send(&ClientMsg::Hello {
        capabilities: Vec::new(),
        client_id: "offers-privacy".into(),
        protocol_version: PROTOCOL_VERSION,
        client_kind: None,
        client_build: None,
        role: None,
    })
    .await;
    c.wait_since(0, "a Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    c.send(&subscribe_resuming()).await;
    c.sync().await;
    c
}

/// Everything one offer left behind, and where.
struct Observed {
    env: Env,
    /// In the offered command.
    marker: String,
    /// In its note.
    note_marker: String,
    command: String,
    offer_id: String,
    starter: Unix,
    late_app: Unix,
    run_only: Unix,
    plain: Unix,
    pretender: Unix,
    tcp: Tcp,
    paired: ws::Conn,
    late_plain: Unix,
    late_tcp: Tcp,
    late_paired: ws::Conn,
    resuming_plain: Unix,
    resuming_paired: ws::Conn,
    /// The JSON of every frame on the daemon's broadcast channel from before
    /// the offer to a fence frame sent after it.
    broadcast: Vec<String>,
}

impl Observed {
    fn secrets(&self) -> [&str; 2] {
        [&self.marker, &self.note_marker]
    }

    fn assert_clean(&self, who: &str, raw: &[String]) {
        for secret in self.secrets() {
            for frame in raw {
                assert!(
                    !contains(frame, secret),
                    "{who} was sent the offer's text ({secret}): {}",
                    &frame[..frame.len().min(300)]
                );
            }
        }
    }

    /// The `command_offers` frame the operator app was sent for the offer.
    fn the_card(&self) -> ServerMsg {
        self.starter
            .log
            .iter()
            .rev()
            .find(|m| {
                matches!(m, ServerMsg::CommandOffers { offers, .. }
                    if offers.iter().any(|o| o.offer_id == self.offer_id))
            })
            .cloned()
            .expect("the app was sent the offer")
    }
}

async fn scenario() -> Observed {
    ws::install_log_capture();
    // Unix connections in connect order: the starting app, a run-only app, a
    // plain process, a pretender, a late app, a late plain process, a resuming
    // plain process.
    let env = Env::start(&[
        Peer::App,
        Peer::App,
        Peer::Script,
        Peer::Script,
        Peer::App,
        Peer::Script,
        Peer::Script,
    ])
    .await;
    let mut starter = env.app().await;
    let mut run_only = env.d.app().await;
    let mut plain = env.d.script().await;
    let mut pretender = env
        .d
        .unix(vec![], Some("mac_app"), &[RUN_UI, OFFERS_UI])
        .await;
    assert!(
        pretender.nonce.is_none(),
        "harness: a claim without a verified bundle is no operator"
    );
    let mut tcp = env.tcp_claiming_offers().await;
    let mut paired = connect_paired(&env.d, "Phone before").await;
    let mut broadcast_rx = env.d.server.tx.subscribe();

    // Something numbered is on the replay ring, so a resuming client has a
    // ring to be replayed from.
    env.d.server.broadcast(ServerMsg::MotherJobs {
        jobs: vec![nostromo::mother::MotherJob {
            id: "ring-control".into(),
            state: "running".into(),
            title: "control".into(),
            ..Default::default()
        }],
        host: None,
    });

    let marker = format!("OFFERMARK{}", uuid::Uuid::new_v4().simple());
    let note_marker = format!("NOTEMARK{}", uuid::Uuid::new_v4().simple());
    let command = format!("echo {marker}\n    echo more");
    let args = json!({ "command": command, "note": note_marker });
    let g = env.offers.begin_session(TAG, Some(&env.d.work));
    let out = env.call(TAG, args.clone()).await;
    let offer_id = out["offer_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the offer was refused: {out}"))
        .to_string();
    env.offers.observe(TAG, g, "toolu_marker", &args, env.now());
    let id = offer_id.clone();
    starter
        .wait_since(0, "the live card", |m| {
            matches!(m, ServerMsg::CommandOffers { tag, offers }
                if tag == TAG && offers.iter().any(|o| o.offer_id == id && o.state == OfferState::Live))
        })
        .await;

    // Everyone who arrives after the offer.
    let mut late_app = env.app().await;
    let mut late_plain = env.d.script().await;
    let mut resuming_plain = resuming_unix(&env.d).await;
    let mut late_tcp = env.tcp_claiming_offers().await;
    let mut late_paired = connect_paired(&env.d, "Phone after").await;
    let mut resuming_paired = resuming_paired(&env.d, "Phone resuming").await;

    // Let everything that was going to arrive arrive.
    for c in [
        &mut starter,
        &mut late_app,
        &mut run_only,
        &mut plain,
        &mut pretender,
        &mut late_plain,
        &mut resuming_plain,
    ] {
        c.sync().await;
    }
    tcp.sync().await;
    late_tcp.sync().await;
    paired.sync().await;
    late_paired.sync().await;
    resuming_paired.sync().await;
    env.d.server.broadcast(ServerMsg::Pong);
    let mut broadcast = Vec::new();
    loop {
        let msg = tokio::time::timeout(WAIT, broadcast_rx.recv())
            .await
            .expect("the fence frame on the broadcast channel")
            .expect("the broadcast channel is open");
        let is_fence = matches!(msg, ServerMsg::Pong);
        broadcast.push(serde_json::to_string(&msg).unwrap());
        if is_fence {
            break;
        }
    }
    loop {
        match broadcast_rx.try_recv() {
            Ok(m) => broadcast.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    for c in [
        &mut run_only,
        &mut plain,
        &mut pretender,
        &mut late_plain,
        &mut resuming_plain,
    ] {
        c.settle_ms(150).await;
    }
    tcp.settle_ms(150).await;
    late_tcp.settle_ms(150).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for p in [&mut paired, &mut late_paired, &mut resuming_paired] {
        p.sync().await;
    }

    Observed {
        env,
        marker,
        note_marker,
        command,
        offer_id,
        starter,
        late_app,
        run_only,
        plain,
        pretender,
        tcp,
        paired,
        late_plain,
        late_tcp,
        late_paired,
        resuming_plain,
        resuming_paired,
        broadcast,
    }
}

fn card_of(frames: &[ServerMsg], offer_id: &str) -> Option<CommandOfferWire> {
    frames.iter().find_map(|m| match m {
        ServerMsg::CommandOffers { offers, .. } => {
            offers.iter().find(|o| o.offer_id == offer_id).cloned()
        }
        _ => None,
    })
}

// ── the one connection that may see it ───────────────────────────────────────

#[tokio::test]
async fn the_operator_connections_that_declared_command_offers_ui_are_sent_the_command_and_the_note(
) {
    let o = scenario().await;
    for (who, c) in [
        (
            "the app that was connected when the offer was made",
            &o.starter,
        ),
        ("the app that connected after it", &o.late_app),
    ] {
        let card = card_of(&c.log, &o.offer_id)
            .unwrap_or_else(|| panic!("{who} was not sent the card: {}", c.summary()));
        assert_eq!(card.command, o.command, "{who}");
        assert_eq!(card.note.as_deref(), Some(o.note_marker.as_str()), "{who}");
        assert_eq!(card.state, OfferState::Live, "{who}");
        assert!(c.raw.iter().any(|r| contains(r, &o.marker)), "{who}");
    }
}

// ── every other connection ───────────────────────────────────────────────────

#[tokio::test]
async fn a_paired_device_never_sees_an_offer_whether_attached_before_after_or_resuming() {
    let o = scenario().await;
    for (who, c) in [
        ("a paired phone attached before the offer", &o.paired),
        ("a paired phone attached after it", &o.late_paired),
        (
            "a paired phone resuming every topic from 0",
            &o.resuming_paired,
        ),
    ] {
        assert!(
            !c.inbox.iter().any(is_offers_frame),
            "{who} was sent an offer frame"
        );
        o.assert_clean(who, &c.raw);
    }
}

#[tokio::test]
async fn a_tcp_peer_never_sees_an_offer_whether_attached_before_or_after() {
    let o = scenario().await;
    for (who, c) in [
        ("a TCP peer attached before the offer", &o.tcp),
        ("a TCP peer attached after it", &o.late_tcp),
    ] {
        assert!(
            !c.log.iter().any(is_offers_frame),
            "{who} was sent an offer frame: {}",
            c.summary()
        );
        o.assert_clean(who, &c.raw);
    }
}

#[tokio::test]
async fn plain_local_peers_and_apps_without_command_offers_ui_never_see_an_offer() {
    let o = scenario().await;
    for (who, c) in [
        (
            "a verified app that declared run_command_ui only",
            &o.run_only,
        ),
        ("a plain local peer", &o.plain),
        (
            "a local peer claiming to be the app and to show offers",
            &o.pretender,
        ),
    ] {
        assert!(
            !c.log.iter().any(is_offers_frame),
            "{who} was sent an offer frame: {}",
            c.summary()
        );
        o.assert_clean(who, &c.raw);
    }
}

#[tokio::test]
async fn a_peer_that_attaches_later_is_not_sent_the_offer_in_its_attach_snapshot() {
    let o = scenario().await;
    assert!(
        !o.late_plain.log.iter().any(is_offers_frame),
        "the attach snapshot held an offer frame: {}",
        o.late_plain.summary()
    );
    o.assert_clean(
        "a plain local peer that attached after the offer",
        &o.late_plain.raw,
    );
    // Control: the snapshot is real (a handshake's worth of frames arrived).
    assert!(
        o.late_plain
            .log
            .iter()
            .any(|m| matches!(m, ServerMsg::Welcome { .. })),
        "{}",
        o.late_plain.summary()
    );
}

#[tokio::test]
async fn the_broadcast_replay_ring_never_holds_an_offer_for_a_resuming_peer() {
    let o = scenario().await;
    // The control: the ring was replayed, with the numbered frame that was on it.
    assert!(
        o.resuming_plain
            .log
            .iter()
            .any(|m| matches!(m, ServerMsg::MotherJobs { .. })),
        "harness: the resuming peer was replayed nothing: {}",
        o.resuming_plain.summary()
    );
    assert!(
        !o.resuming_plain.log.iter().any(is_offers_frame),
        "the replay held an offer frame: {}",
        o.resuming_plain.summary()
    );
    o.assert_clean(
        "a plain local peer resuming every topic from 0",
        &o.resuming_plain.raw,
    );
}

#[tokio::test]
async fn a_broadcast_subscriber_never_sees_an_offer_or_its_text() {
    let o = scenario().await;
    assert!(
        o.broadcast.len() >= 2,
        "the subscriber saw the numbered frame and the fence at least"
    );
    for json in &o.broadcast {
        let v: Value = serde_json::from_str(json).unwrap();
        assert_ne!(
            v["type"].as_str().unwrap_or(""),
            "command_offers",
            "an offer frame on broadcast_tx"
        );
        for secret in o.secrets() {
            assert!(
                !contains(json, secret),
                "the offer's text on broadcast_tx: {}",
                &json[..json.len().min(300)]
            );
        }
    }
}

// ── a satellite uplink, both directions, and the primary's ingest ────────────

#[tokio::test]
async fn a_satellite_neither_publishes_nor_is_sent_nor_is_admitted_an_offer_frame() {
    let o = scenario().await;
    let frame = o.the_card();
    let tags = SensitiveTags::in_memory();
    // A satellite that stamps its own host on the frame, as a later change that
    // made offers host-carrying would.
    let mut wire = serde_json::to_value(&frame).unwrap();
    wire["host"] = json!("kobe");
    let stamped: ServerMsg = serde_json::from_value(wire).expect("a frame with a host decodes");

    for egress in [Egress::Personal, Egress::Work] {
        // What the satellite sends the primary.
        let mut forwarder = Forwarder::new(
            "kobe".into(),
            egress,
            [7u8; 32],
            tags.clone(),
            vec!["admin-portal".into()],
            None,
        );
        for copy in [frame.clone(), stamped.clone()] {
            assert!(
                forwarder.publish(copy.clone()).is_none(),
                "{egress:?}: an offer frame was published by a satellite"
            );
            assert!(
                forwarder.republish(copy).is_none(),
                "{egress:?}: an offer frame was republished from a retained copy"
            );
        }
        // What the primary admits from it.
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress,
        };
        for copy in [frame.clone(), stamped.clone()] {
            assert!(
                ingest_from_satellite(&record, copy, &tags).is_err(),
                "{egress:?}: the primary admitted an offer frame from a satellite"
            );
        }
    }

    // What the primary writes to a satellite, at every level of trust.
    for admin in [
        SatelliteAdmin::Full,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::ReadOnly,
        SatelliteAdmin::Off,
    ] {
        let trust = PeerTrust::Satellite { admin };
        assert!(!may_receive(trust, &frame, &tags), "{trust:?}");
        assert!(outbound(trust, frame.clone(), &tags).is_none(), "{trust:?}");
    }
}

// ── the log and the audit file ───────────────────────────────────────────────

#[tokio::test]
async fn no_log_line_holds_the_offered_command_or_its_note() {
    let o = scenario().await;
    // The capture works from a std thread at debug level.
    let probe = format!("LOGPROBE-{}", uuid::Uuid::new_v4());
    let p = probe.clone();
    std::thread::spawn(move || tracing::debug!("{p}"))
        .join()
        .unwrap();
    let logs = ws::captured_logs();
    assert!(
        logs.contains(&probe),
        "the TRACE capture did not record a debug line from a std thread"
    );
    for secret in o.secrets() {
        assert!(
            !logs.contains(secret),
            "a log line holds {secret}:\n{}",
            logs.lines()
                .filter(|l| l.contains(secret))
                .take(5)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[tokio::test]
async fn the_audit_file_holds_ids_a_digest_and_counts_never_the_offered_command_or_its_note() {
    let o = scenario().await;
    let made = o
        .env
        .d
        .wait_audit("offer_made", 1, |l| l["event"] == "offer_made")
        .await;
    assert_eq!(made[0]["offer_id"], o.offer_id.as_str());
    assert_eq!(made[0]["tag"], TAG);
    assert_eq!(made[0]["sha256"], sha256_hex(&o.command).as_str());
    assert_eq!(made[0]["bytes"], o.command.len());
    assert_eq!(made[0]["lines"], 2);
    let bound = o
        .env
        .d
        .wait_audit("offer_bound", 1, |l| l["event"] == "offer_bound")
        .await;
    assert_eq!(bound[0]["offer_id"], o.offer_id.as_str());
    assert_eq!(bound[0]["tool_use_id"], "toolu_marker");

    let text = o.env.d.audit_text();
    for secret in o.secrets() {
        assert!(
            !text.contains(secret),
            "the audit file holds {secret}:\n{text}"
        );
    }
    assert!(!text.contains("OFFERMARK") && !text.contains("NOTEMARK"));
    assert!(
        !text.contains("echo"),
        "the command's text is in the audit file:\n{text}"
    );
}

// ── an operator connection whose re-check failed ─────────────────────────────

/// The pid the connection that will fail its re-check is accepted with.
const REVOKED_PID: i32 = 9001;

/// One live offer, with a marker in its command and one in its note.
struct MadeOffer {
    generation: u64,
    offer_id: String,
    marker: String,
    note_marker: String,
}

/// Make an offer for focus `tag` the way an agent does (the MCP tool, then the
/// focus's own stdout showing the call), and wait until `watchers` are sent it
/// live.
async fn make_live_offer(env: &Env, tag: &str, watchers: &mut [&mut Unix]) -> MadeOffer {
    let marker = format!("OFFERMARK{}", uuid::Uuid::new_v4().simple());
    let note_marker = format!("NOTEMARK{}", uuid::Uuid::new_v4().simple());
    let args = json!({ "command": format!("echo {marker}"), "note": note_marker });
    let generation = env.offers.begin_session(tag, Some(&env.d.work));
    let out = env.call(tag, args.clone()).await;
    let offer_id = out["offer_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the offer was refused: {out}"))
        .to_string();
    env.offers
        .observe(tag, generation, "toolu_revoked", &args, env.now());
    for w in watchers.iter_mut() {
        let id = offer_id.clone();
        w.wait_since(0, "the live card", |m| {
            matches!(m, ServerMsg::CommandOffers { offers, .. }
                if offers.iter().any(|o| o.offer_id == id && o.state == OfferState::Live))
        })
        .await;
    }
    MadeOffer {
        generation,
        offer_id,
        marker,
        note_marker,
    }
}

/// Nothing at or after log index `from` of `c` is an offer frame or carries
/// any of `secrets`.
fn assert_no_offer_since(c: &Unix, from: usize, secrets: &[&str], what: &str) {
    let frames: Vec<&ServerMsg> = c.log[from..]
        .iter()
        .filter(|m| is_offers_frame(m))
        .collect();
    assert!(
        frames.is_empty(),
        "{what}: the revoked connection was sent an offer frame: {frames:?}"
    );
    for raw in &c.raw[from..] {
        for secret in secrets {
            assert!(
                !contains(raw, secret),
                "{what}: the revoked connection was sent the offer's text ({secret}): {}",
                &raw[..raw.len().min(300)]
            );
        }
    }
}

#[tokio::test]
async fn an_operator_connection_that_failed_its_re_check_is_sent_no_offer_made_or_changed_after_it()
{
    let env = Env::start(&[Peer::App, Peer::AppPid(REVOKED_PID)]).await;
    let mut control = env.app().await;
    let mut revoked = env.app().await;

    // An offer exists before the revocation: the connection is the operator's
    // and is shown it (the control for everything below).
    let first = make_live_offer(&env, TAG, &mut [&mut control, &mut revoked]).await;

    // Its re-check fails (the daemon makes one before it acts on a stop): the
    // capability is revoked for good.
    env.d.verifier.fail(REVOKED_PID);
    revoked.stop("no-such-run").await;
    revoked.sync().await;
    let revoked_at = revoked.mark();

    // A new offer in another focus, then the first offer's session ending.
    let second = make_live_offer(&env, OTHER_TAG, &mut [&mut control]).await;
    env.offers.session_ended(TAG, first.generation);
    let id = first.offer_id.clone();
    control
        .wait_since(0, "the first offer expiring", |m| {
            matches!(m, ServerMsg::CommandOffers { offers, .. }
                if offers.iter().any(|o| o.offer_id == id && o.state == OfferState::ExpiredSession))
        })
        .await;

    revoked.sync().await;
    revoked.settle_ms(300).await;
    assert_no_offer_since(
        &revoked,
        revoked_at,
        &[
            &first.marker,
            &first.note_marker,
            &second.marker,
            &second.note_marker,
        ],
        "after the re-check failed",
    );
    // The control app was sent the live card for the second offer.
    assert!(card_of(&control.log, &second.offer_id).is_some());
}

#[tokio::test]
async fn an_offer_frame_queued_for_a_connection_when_its_re_check_fails_is_never_written() {
    let env = Env::start(&[Peer::App, Peer::AppPid(REVOKED_PID)]).await;
    let mut control = env.app().await;
    let mut revoked = env.app().await;
    let first = make_live_offer(&env, TAG, &mut [&mut control, &mut revoked]).await;

    // Freeze the daemon inside the re-check of the next stop, and make the
    // check fail when it is let go.
    env.d.verifier.hold(REVOKED_PID);
    env.d.verifier.fail(REVOKED_PID);
    revoked.stop("no-such-run").await;
    eventually("the daemon to be inside the re-check", || {
        env.d.verifier.blocked() == 1
    })
    .await;
    revoked.settle_ms(300).await;
    let revoked_at = revoked.mark();

    // While it is frozen the connection is still attached, so the offers pile
    // up behind the check: a new offer, and the first one's session ending.
    let second = make_live_offer(&env, OTHER_TAG, &mut [&mut control]).await;
    env.offers.session_ended(TAG, first.generation);
    let id = first.offer_id.clone();
    control
        .wait_since(0, "the first offer expiring", |m| {
            matches!(m, ServerMsg::CommandOffers { offers, .. }
                if offers.iter().any(|o| o.offer_id == id && o.state == OfferState::ExpiredSession))
        })
        .await;

    env.d.verifier.release(REVOKED_PID);
    revoked.sync().await;
    revoked.settle_ms(500).await;
    assert_no_offer_since(
        &revoked,
        revoked_at,
        &[
            &first.marker,
            &first.note_marker,
            &second.marker,
            &second.note_marker,
        ],
        "queued behind the re-check",
    );
}
