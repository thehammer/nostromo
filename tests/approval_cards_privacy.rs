//! The privacy proof of approval cards: what a held tool-permission prompt says
//! reaches one eligible Act device's routed attach and nothing else but the
//! places that already held it.
//!
//! One held Bash request carries a canary (assembled at run time, so the literal
//! is not in this source) while all of these are attached at once:
//!
//! 1. an eligible Act device's routed attach with `approval_cards: true`: **the
//!    only network receiver of the canary**;
//! 2. the same device attached with `approval_cards: false`;
//! 3. a watch-tier paired device attached to the same focus;
//! 4. an Act device this host has not accepted;
//! 5. an accepted Act device with the switch off (its own scenario);
//! 6. a TCP peer of the primary;
//! 7. a plain local peer, on the primary and on the satellite;
//! 8. a subscriber on each daemon's broadcast channel;
//! 9. every frame the primary admitted from a satellite's uplink;
//! 10. a **work**-egress satellite holding its own prompt with the same canary;
//! 11. the push engine's input (`src/push/mod.rs` has the unit test);
//! 12. a TRACE-level capture of every log line;
//! 13. the Device activity log;
//! 14. the activity store, and every file the two daemons wrote.
//!
//! (A routed attach has always been sent the focus's tool calls in its
//! transcript, as the assistant wrote them; those `session_turn*` frames are
//! unchanged and are not what is measured here.)
//!
//! An Apple Watch is the same proof on the wrist (the `watch_*` tests at the end):
//! its card comes over `POST /v1/watch/attach`, and the canary is in that answer
//! to an eligible (Act, accepted) watch and nowhere else; the internal
//! end-of-replay marker of that attach is on no device's wire.
//!
//! The canary may appear in exactly: (1), the verified operator app's
//! `approval_request`, and the approvals audit file (which already holds tool
//! inputs locally). Each `#[test]` re-runs the scenario and asserts one channel,
//! so a failure names the leak.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/act_world.rs");
include!("support/approvals_helpers.rs");
include!("support/watch_act_world.rs");

use nostromo::ipc::device_sharing::{MarkCode, MarkReason, SharingSetting};
use nostromo::ipc::peer::{classify_server_msg, may_receive, outbound, PeerTrust, SensitiveTags};
use tokio::sync::broadcast::error::TryRecvError;

/// The canary: unique per scenario, not in this file's text.
fn make_canary() -> String {
    ["can", "ary-", &uuid::Uuid::new_v4().simple().to_string()].concat()
}

/// What one scenario left behind, channel by channel.
struct Observed {
    canary: String,
    /// (1) the eligible device's attach with cards (raw JSON of every frame).
    eligible: Vec<String>,
    /// (2) the same device, attached without the flag.
    no_flag: Vec<String>,
    /// (3) a watch-tier device on the same focus.
    watch: Vec<String>,
    /// (4) an Act device the host has not accepted.
    unaccepted: Vec<String>,
    /// (6) a TCP peer of the primary.
    tcp: Vec<String>,
    /// (7) plain local peers: on the primary, on the satellite.
    plain_primary: Vec<String>,
    plain_sat: Vec<String>,
    /// (8) each daemon's broadcast channel.
    sat_broadcast: Vec<String>,
    primary_broadcast: Vec<String>,
    /// (10) the work satellite's own broadcast, and what the primary heard of it.
    work_broadcast: Vec<String>,
    /// (12) every log line of the process.
    logs: String,
    /// (13) the satellite's and the primary's Device activity logs.
    sat_activity: String,
    primary_activity: String,
    /// (14) every file under the two daemons' directories that holds the canary,
    /// and the activity events recorded for the focus.
    files_with_canary: Vec<PathBuf>,
    activity_events: usize,
    /// The operator app's own frames (it may see the canary).
    app: Vec<String>,
    /// The Mac's approvals audit file(s) hold the canary (they already do).
    audit_holds_canary: bool,
    /// The eligible device was sent the card.
    card: Option<DeviceApprovalCardWire>,
}

fn json_of(frames: Vec<ServerMsg>) -> Vec<String> {
    frames
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect()
}

/// List the host's focuses, then attach, as a phone does. The primary routes an
/// attach only for a focus the host has published to it, which it learns from
/// the host's registry frames and from the answers to a focus list: sent back
/// to back, the attach can reach the primary before that answer and be refused
/// there (`stays_on_host`), and then no transcript and no card follow.
async fn attach(conn: &mut Conn, cards: bool) {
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
        approval_cards: cards,
    })
    .await;
}

fn walk(dir: &Path, hits: &mut Vec<PathBuf>, canary: &str) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, hits, canary);
        } else if std::fs::read(&path)
            .map(|b| String::from_utf8_lossy(&b).contains(canary))
            .unwrap_or(false)
        {
            hits.push(path);
        }
    }
}

async fn scenario(switch_on: bool) -> Observed {
    install_log_capture();
    let canary = make_canary();
    let mut w = World::new().await;
    if switch_on {
        w.enable_approvals();
    }
    let mut sat_broadcast_rx = w.sat.server.tx.subscribe();
    let mut primary_broadcast_rx = w.primary.server.tx.subscribe();

    // The peers, in the order they connect.
    let mut watch = Phone::new(&w.primary, "Watch iPad").await;
    let mut unaccepted = Phone::new(&w.primary, "Unaccepted iPhone").await;
    let other_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut unaccepted, &other_key).await;
    let mut no_flag = w.phone.second_connection(&w.primary).await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain_primary = w.primary.unix(vec![], false).await;
    let mut plain_sat = Rig::unix_at(&w.sat.socket, vec![]).await;

    // A work satellite, with a prompt of its own that carries the same canary.
    let work = join_with(&w.primary, "wk", Egress::Work, true, &Opts::default()).await;
    let mut work_app = App::connect(&work.socket).await;
    let mut work_broadcast_rx = work.server.tx.subscribe();
    let work_fake = spawn_fake_session(&work, "cody-w");
    open_registry(&work, &[("cody-w", "/code/blog")]);
    // The satellite sessions guard ends all sessions at drop.
    let _work_guard = SatelliteSessions(Arc::clone(&work.session_mgr));

    attach(&mut w.phone.conn, true).await;
    attach(&mut no_flag.conn, false).await;
    attach(&mut watch.conn, true).await;
    attach(&mut unaccepted.conn, true).await;
    attach(&mut tcp, true).await;
    for c in [
        &mut w.phone.conn,
        &mut no_flag.conn,
        &mut watch.conn,
        &mut unaccepted.conn,
        &mut tcp,
    ] {
        c.sync().await;
    }
    // Every paired device's attach took: a refused one is sent no transcript and
    // no card, and "it was sent no canary" would hold for no reason.
    for c in [
        &mut w.phone.conn,
        &mut no_flag.conn,
        &mut watch.conn,
        &mut unaccepted.conn,
    ] {
        c.next_matching(
            "the attach's transcript snapshot",
            |m| matches!(m, ServerMsg::SessionTurns { tag, .. } if tag == TAG),
        )
        .await;
    }
    // Let every attach settle before the prompt arrives.
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.phone_record().await;

    // The prompt: a command carrying the canary, held on both satellites.
    let command = format!("echo {canary}");
    let wire = w.hold_bash("canary", &command).await;
    write_fixture(
        &work_fake,
        "canary_w",
        "Bash",
        json!({ "command": command, "description": "d" }),
        None,
    );
    say(&work, "cody-w", "please FIXTURE:canary_w");
    let _work_request = work_app.next_request().await;

    let card = if switch_on {
        Some(w.next_card().await)
    } else {
        None
    };
    // Everything else gets a moment to (wrongly) arrive.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    w.sat.server.broadcast(ServerMsg::Pong);
    w.primary.server.broadcast(ServerMsg::Pong);

    let eligible = w.phone_record().await;
    // The device answers (a Deny), so the answer path's logging is in the capture too.
    if let Some(card) = &card {
        let msg = w.approve_msg(card, "deny");
        let story = w.run(&msg).await;
        assert_eq!(
            story.last().map(|o| o.0),
            Some(ActState::Answered),
            "{story:?}"
        );
    }
    let eligible: Vec<String> = eligible.lines().map(str::to_owned).collect();
    let collect = |c: &mut Conn| {
        json_of(c.take_all())
            .into_iter()
            .chain(c.raw.clone())
            .collect::<Vec<String>>()
    };
    for c in [
        &mut no_flag.conn,
        &mut watch.conn,
        &mut unaccepted.conn,
        &mut tcp,
        &mut plain_primary,
        &mut plain_sat,
    ] {
        c.sync().await;
    }
    let no_flag_frames = collect(&mut no_flag.conn);
    let watch_frames = collect(&mut watch.conn);
    let unaccepted_frames = collect(&mut unaccepted.conn);
    let tcp_frames = collect(&mut tcp);
    let plain_primary_frames = collect(&mut plain_primary);
    let plain_sat_frames = collect(&mut plain_sat);

    let drain = |rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>| {
        let mut out = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
                Err(TryRecvError::Lagged(_)) => continue,
                Err(_) => return out,
            }
        }
    };
    let sat_broadcast = drain(&mut sat_broadcast_rx);
    let primary_broadcast = drain(&mut primary_broadcast_rx);
    let work_broadcast = drain(&mut work_broadcast_rx);

    // The Mac's own app sees its request (and so may the canary).
    let mut app = json_of(std::mem::take(&mut w.app.inbox));
    app.push(serde_json::to_string(&wire).unwrap());

    let mut files = Vec::new();
    walk(w.sat.tmp.path(), &mut files, &canary);
    walk(
        w.primary.registry_path.parent().unwrap(),
        &mut files,
        &canary,
    );
    walk(work.tmp.path(), &mut files, &canary);
    // The CLI's own logs hold what the CLI sent (it is the one asking), and the
    // approvals audit holds tool inputs locally: both are expected.
    let audit_holds_canary = files
        .iter()
        .any(|p| p.components().any(|c| c.as_os_str() == "approvals"));
    files.retain(|p| {
        !p.components().any(|c| {
            let c = c.as_os_str().to_string_lossy();
            c == "approvals" || c.starts_with("fake-")
        })
    });
    let activity_events = {
        let mgr = w.sat.session_mgr.lock().unwrap();
        mgr.activity_streams_for_focus(TAG).len()
    };

    Observed {
        canary: canary.clone(),
        eligible,
        no_flag: no_flag_frames,
        watch: watch_frames,
        unaccepted: unaccepted_frames,
        tcp: tcp_frames,
        plain_primary: plain_primary_frames,
        plain_sat: plain_sat_frames,
        sat_broadcast,
        primary_broadcast,
        work_broadcast,
        logs: captured_logs(),
        sat_activity: raw_log(&sat_log(&w.sat)),
        primary_activity: raw_log(&primary_log(&w.primary)),
        files_with_canary: files,
        activity_events,
        app,
        audit_holds_canary,
        card,
    }
}

/// Frames that quote the canary, other than the transcript's own: a routed
/// attach is already sent the focus's tool calls as the assistant wrote them
/// (`session_turn*`, trimmed by the chat redactor), which is how it was before
/// cards and is unchanged. What cards add is the approval view, so that is what
/// is checked.
fn leaks(frames: &[String], canary: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|f| f.contains(canary))
        .filter(|f| !f.starts_with("{\"type\":\"session_turn"))
        .map(|f| f.chars().take(300).collect())
        .collect()
}

fn has_card(frames: &[String]) -> bool {
    frames
        .iter()
        .any(|f| f.contains("\"session_approval_card\""))
}

// ── (1) the one receiver ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_eligible_device_with_cards_gets_the_canary_in_its_card() {
    let o = scenario(true).await;
    assert!(has_card(&o.eligible), "{:#?}", o.eligible);
    assert!(o.card.is_some());
    assert!(!leaks(&o.eligible, &o.canary).is_empty());
    // The card is the only frame of it that carries the text.
    for frame in leaks(&o.eligible, &o.canary) {
        assert!(
            frame.contains("session_approval_card"),
            "the canary in a frame that is not the card: {frame}"
        );
    }
    // The Mac's app held it already.
    assert!(!leaks(&o.app, &o.canary).is_empty());
    assert!(
        o.audit_holds_canary,
        "the approvals audit holds tool inputs"
    );
}

// ── (2) to (4), (6): other attaches ───────────────────────────────────────────

#[tokio::test]
async fn the_same_device_without_the_flag_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(true).await;
    assert!(!has_card(&o.no_flag));
    assert!(
        leaks(&o.no_flag, &o.canary).is_empty(),
        "{:#?}",
        leaks(&o.no_flag, &o.canary)
    );
}

#[tokio::test]
async fn a_watch_tier_device_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(true).await;
    assert!(!has_card(&o.watch));
    assert!(
        leaks(&o.watch, &o.canary).is_empty(),
        "{:#?}",
        leaks(&o.watch, &o.canary)
    );
}

#[tokio::test]
async fn an_unaccepted_act_device_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(true).await;
    assert!(!has_card(&o.unaccepted));
    assert!(leaks(&o.unaccepted, &o.canary).is_empty());
}

#[tokio::test]
async fn an_accepted_device_with_the_switch_off_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(false).await;
    assert!(!has_card(&o.eligible));
    assert!(
        leaks(&o.eligible, &o.canary).is_empty(),
        "{:#?}",
        leaks(&o.eligible, &o.canary)
    );
}

#[tokio::test]
async fn a_tcp_peer_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(true).await;
    assert!(!has_card(&o.tcp));
    assert!(
        leaks(&o.tcp, &o.canary).is_empty(),
        "{:#?}",
        leaks(&o.tcp, &o.canary)
    );
}

// ── (7) plain local peers, (8) the broadcast channels ────────────────────────

#[tokio::test]
async fn a_plain_local_peer_is_sent_neither_the_card_nor_the_canary() {
    let o = scenario(true).await;
    for (what, frames) in [
        ("on the primary", &o.plain_primary),
        ("on the satellite", &o.plain_sat),
    ] {
        assert!(!has_card(frames), "{what}");
        assert!(
            leaks(frames, &o.canary).is_empty(),
            "{what}: {:#?}",
            leaks(frames, &o.canary)
        );
    }
}

#[tokio::test]
async fn no_broadcast_channel_carries_a_card_and_only_the_apps_request_carries_the_canary() {
    let o = scenario(true).await;
    for (what, frames) in [
        ("the satellite's", &o.sat_broadcast),
        ("the primary's", &o.primary_broadcast),
    ] {
        assert!(!has_card(frames), "{what} broadcast channel carries a card");
    }
    // The satellite's channel carries the prompt for the Mac's own app, as
    // `approval_request` (and its snapshot): that and nothing else.
    for frame in leaks(&o.sat_broadcast, &o.canary) {
        assert!(
            frame.contains("approval_request") || frame.contains("approvals_snapshot"),
            "{frame}"
        );
    }
    assert!(leaks(&o.primary_broadcast, &o.canary).is_empty());
}

// ── (9), (10) uplink ──────────────────────────────────────────────────────────

#[tokio::test]
async fn nothing_the_primary_admitted_from_an_uplink_carries_the_canary() {
    let o = scenario(true).await;
    // Everything the primary admitted from a satellite is published on its channel.
    assert!(leaks(&o.primary_broadcast, &o.canary).is_empty());
    assert!(!has_card(&o.primary_broadcast));
}

#[tokio::test]
async fn a_work_egress_satellite_keeps_its_prompt_and_sends_no_card() {
    let o = scenario(true).await;
    // The work satellite's own daemon (its Mac app's channel) held the prompt...
    assert!(!has_card(&o.work_broadcast));
    // ...and the primary heard none of it.
    assert!(leaks(&o.primary_broadcast, &o.canary).is_empty());
    assert!(leaks(&o.eligible, &o.canary)
        .iter()
        .all(|f| f.contains("session_approval_card")));
}

// ── (12) the logs, (13) the Device activity log, (14) every file ─────────────

#[tokio::test]
async fn no_log_line_carries_the_canary_the_card_text_or_a_nonce() {
    let o = scenario(true).await;
    assert!(!o.logs.contains(&o.canary), "a log line quotes the command");
    if let Some(card) = &o.card {
        assert!(!o.logs.contains(&card.nonce), "a log line quotes a nonce");
        assert!(
            !o.logs.contains(&card.card_digest),
            "a log line quotes a digest"
        );
    }
}

#[tokio::test]
async fn the_device_activity_logs_never_hold_the_canary() {
    let o = scenario(true).await;
    assert!(!o.sat_activity.contains(&o.canary));
    assert!(!o.primary_activity.contains(&o.canary));
}

#[tokio::test]
async fn the_canary_is_written_to_no_file_but_the_approvals_audit() {
    let o = scenario(true).await;
    assert!(
        o.files_with_canary.is_empty(),
        "files holding the canary: {:#?}",
        o.files_with_canary
    );
    assert_eq!(o.activity_events, 0, "the activity store recorded events");
}

// ── every card frame is withheld from every network trust ────────────────────

#[test]
fn every_card_frame_is_withheld_from_every_network_trust() {
    use nostromo::ipc::devices::SatelliteAdmin;
    let card: DeviceApprovalCardWire = serde_json::from_value(json!({
        "card_id": "c".repeat(43), "stall_id": "s".repeat(16), "nonce": "n".repeat(22),
        "card_digest": "d".repeat(43), "agent": {"name": "Cody"}, "tool_name": "Bash",
        "display_name": "Bash", "tool_kind": "bash", "mcp": null,
        "display": {"lines": [], "invisible_count": 0, "non_ascii_count": 0, "unparsed": false},
        "text_omitted": false, "cwd": null, "reason_kind": "other", "description": null,
        "preview": null, "created_at_ms": 1, "deadline_at_ms": 2, "deny_only": null
    }))
    .unwrap();
    let msg = ServerMsg::SessionApprovalCard {
        tag: "t".into(),
        host: Some("sat".into()),
        card,
    };
    let tags = SensitiveTags::default();
    let trusts = [
        PeerTrust::OperatorApp,
        PeerTrust::LocalOther,
        PeerTrust::Routed,
        PeerTrust::Paired,
        PeerTrust::Tcp,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Off,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::ReadOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::RevokeOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
    ];
    for trust in trusts {
        assert!(!may_receive(trust, &msg, &tags), "{trust:?}");
        assert!(outbound(trust, msg.clone(), &tags).is_none(), "{trust:?}");
    }
    assert!(matches!(
        classify_server_msg(&msg),
        nostromo::ipc::peer::ServerClass::ActCard("t")
    ));
    // A work host never publishes a card, an approvals gate or the switch.
    let state_msg = ServerMsg::DeviceApprovalsState {
        request_id: None,
        enabled: Some(true),
        error: None,
    };
    for frame in [&msg, &state_msg] {
        assert!(
            nostromo::ipc::peer::redact_for_uplink_metadata(frame.clone(), &[7u8; 32], &tags)
                .is_none(),
            "{frame:?}"
        );
    }
    // The switch's state is local only: never to a network trust either.
    let state = ServerMsg::DeviceApprovalsState {
        request_id: None,
        enabled: Some(true),
        error: None,
    };
    for trust in trusts {
        assert_eq!(
            may_receive(trust, &state, &tags),
            !trust.is_network(),
            "{trust:?}"
        );
    }
}

// ── (11) the push engine ──────────────────────────────────────────────────────

#[test]
fn no_device_approval_frame_is_ingested_or_dispatched_by_the_push_engine() {
    use nostromo::push::{Dispatched, PushEngine};
    let dir = tempfile::tempdir().unwrap();
    let cfg = nostromo::config::PushConfig {
        state_dir: Some(dir.path().join("push")),
        ..Default::default()
    };
    let engine = PushEngine::with_sender(
        Arc::new(move || cfg.clone()),
        "local".into(),
        None,
        Arc::new(nostromo::push::transport::RecordingTransport::new()),
        nostromo::push::SenderInfo::default(),
    )
    .expect("engine");
    let card: DeviceApprovalCardWire = serde_json::from_value(json!({
        "card_id": "c".repeat(43), "stall_id": "s".repeat(16), "nonce": "n".repeat(22),
        "card_digest": "d".repeat(43), "agent": {"name": "Cody"}, "tool_name": "Bash",
        "display_name": "Bash", "tool_kind": "bash", "mcp": null,
        "display": {"lines": [], "invisible_count": 0, "non_ascii_count": 0, "unparsed": false},
        "text_omitted": false, "cwd": null, "reason_kind": "other", "description": null,
        "preview": null, "created_at_ms": 1, "deadline_at_ms": 2, "deny_only": null
    }))
    .unwrap();
    let frames = [
        ServerMsg::SessionApprovalCard {
            tag: "t".into(),
            host: None,
            card,
        },
        ServerMsg::SessionDeviceGate {
            tag: "t".into(),
            host: None,
            open: true,
            approvals: Some(ApprovalsGate::Open),
            images: None,
        },
        ServerMsg::DeviceApprovalsState {
            request_id: None,
            enabled: Some(true),
            error: None,
        },
    ];
    for frame in frames {
        assert!(!engine.ingest(frame, chrono::Utc::now()));
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    for msg in [
        ClientMsg::DeviceApprovalsGet {
            request_id: "r".into(),
        },
        ClientMsg::DeviceApprovalsSet {
            request_id: "r".into(),
            enabled: true,
            operator_nonce: None,
        },
    ] {
        assert_eq!(
            engine.dispatch(&msg, PeerTrust::Paired, Some("d1"), &tx),
            Dispatched::NotHandled
        );
    }
}

// ── held sessions: session sharing decides who may be sent a card ────────────
//
// A session this Mac holds from devices (kept, remote-shell evidence, a mark
// with no reason, a protected repo) never yields a card, whatever the sharing
// setting says; one sharing has opened to devices does. The same canary rule as
// above: outside the eligible device's card it may not appear at all.

fn sharing(on: bool) -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: on,
        ..SharingSetting::default()
    }
}

fn work_item_mark() -> MarkReason {
    MarkReason::new(MarkCode::WorkItem, chrono::Utc::now())
}

fn remote_shell_mark() -> MarkReason {
    MarkReason::remote_shell(Some("production".into()), chrono::Utc::now())
}

fn sat_tags(sat: &Sat) -> SensitiveTags {
    sat.session_mgr.lock().unwrap().sensitive_tags()
}

async fn held_world(on: bool, mark: Option<MarkReason>, phi: Option<Vec<String>>) -> World {
    let w = World::new_with(Opts {
        phi_repos: phi,
        ..Opts::default()
    })
    .await;
    w.enable_approvals();
    let audit = w.sat.tmp.path().join("audit").join("sharing.jsonl");
    sat_tags(&w.sat).configure_sharing(
        sharing(on),
        w.sat.tmp.path().join("session-sharing.json"),
        Arc::new(nostromo::terminal::audit::AuditLog::open(&audit).unwrap()),
    );
    if let Some(mark) = mark {
        sat_tags(&w.sat).mark_tag_for(TAG, mark);
    }
    w
}

/// Everything the phone was sent so far, as JSON.
async fn phone_frames(w: &mut World) -> Vec<String> {
    w.phone.conn.sync().await;
    let c = &mut w.phone.conn;
    json_of(c.take_all())
        .into_iter()
        .chain(c.raw.clone())
        .collect()
}

/// Attach the phone with cards, hold a prompt carrying a canary, and expect no
/// card, no canary and a closed refusal to an answer.
async fn expect_no_card(mut w: World) {
    let canary = make_canary();
    attach(&mut w.phone.conn, true).await;
    w.phone.conn.sync().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let wire = w.hold_bash("held", &format!("echo {canary}")).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let frames = phone_frames(&mut w).await;
    assert!(!has_card(&frames), "a card for a held session: {frames:#?}");
    assert!(
        leaks(&frames, &canary).is_empty(),
        "{:#?}",
        leaks(&frames, &canary)
    );
    let msg = w.approve_msg(&fake_card(&wire), "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn sharing_off_and_a_sensitive_marked_session_is_sent_no_card() {
    expect_no_card(held_world(false, Some(work_item_mark()), None).await).await;
}

#[tokio::test]
async fn sharing_on_and_remote_shell_evidence_is_sent_no_card() {
    expect_no_card(held_world(true, Some(remote_shell_mark()), None).await).await;
}

#[tokio::test]
async fn a_protected_repository_is_sent_no_card_with_sharing_off_or_on() {
    for on in [false, true] {
        expect_no_card(held_world(on, None, Some(vec!["blog".into()])).await).await;
    }
}

#[tokio::test]
async fn a_session_kept_before_the_prompt_is_sent_no_card() {
    let w = held_world(true, None, None).await;
    sat_tags(&w.sat).keep_session(TAG).unwrap();
    expect_no_card(w).await;
}

#[tokio::test]
async fn sharing_on_and_a_work_item_mark_sends_the_card_to_the_eligible_device_only() {
    let mut w = held_world(true, Some(work_item_mark()), None).await;
    let canary = make_canary();
    w.attach_cards().await;
    let mut other = w.phone.second_connection(&w.primary).await;
    attach(&mut other.conn, false).await;
    other.conn.sync().await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    attach(&mut tcp, true).await;
    tcp.sync().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _wire = w.hold_bash("shared", &format!("echo {canary}")).await;
    let card = w.next_card().await;
    assert!(!card.card_id.is_empty());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    for (who, frames) in [
        ("the same device without the flag", {
            other.conn.sync().await;
            let c = &mut other.conn;
            json_of(c.take_all())
                .into_iter()
                .chain(c.raw.clone())
                .collect::<Vec<_>>()
        }),
        ("a tcp peer", {
            tcp.sync().await;
            json_of(tcp.take_all())
                .into_iter()
                .chain(tcp.raw.clone())
                .collect::<Vec<_>>()
        }),
    ] {
        assert!(!has_card(&frames), "{who}: {frames:#?}");
        assert!(leaks(&frames, &canary).is_empty(), "{who}");
    }
}

#[tokio::test]
async fn a_keep_while_a_card_is_outstanding_withdraws_it_and_closes_the_answer() {
    let mut w = held_world(true, Some(work_item_mark()), None).await;
    w.attach_cards().await;
    let canary = make_canary();
    let wire = w.hold_bash("rekept", &format!("echo {canary}")).await;
    let card = w.next_card().await;
    sat_tags(&w.sat).keep_session(TAG).unwrap();
    // The attach ends: the device is told the session stays on the host.
    w.phone
        .conn
        .next_matching("the withdrawal", |m| {
            matches!(m, ServerMsg::SessionAttachRefused { .. })
        })
        .await;
    // What came before the withdrawal (the card itself) is not what is measured.
    let _ = phone_frames(&mut w).await;
    w.phone.conn.raw.clear();
    // A late answer is refused, closed, and the CLI is untouched.
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
    assert!(w.is_held(&wire.tool_use_id));
    // Nothing after the withdrawal carries a card or the canary again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let frames = phone_frames(&mut w).await;
    assert!(!has_card(&frames), "{frames:#?}");
    assert!(leaks(&frames, &canary).is_empty());
}

// ── level-triggered emission: a withdrawn card comes back with eligibility ───

/// The device holds the card while it is eligible. When the gate closes (the
/// card is withdrawn: the gate frame says so) and opens again, the stall is
/// still outstanding, so the device must be given the card again: the same card
/// id, nonce and digest, never a second nonce.
#[tokio::test]
async fn a_card_withdrawn_by_the_switch_is_sent_again_with_the_same_nonce_when_it_reopens() {
    let mut w = held_world(true, None, None).await;
    w.attach_cards().await;
    let wire = w.hold_bash("reopen", "echo reopen").await;
    let first = w.next_card().await;

    w.disable_approvals();
    w.phone
        .conn
        .next_matching("the gate closing", |m| {
            approvals_gate_of(m) == Some(ApprovalsGate::SwitchedOff)
        })
        .await;
    // While the gate is closed the answer is refused too.
    let msg = w.approve_msg(&first, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::ApprovalsOff)]);

    w.enable_approvals();
    let again = w.next_card().await;
    assert_eq!(again.card_id, first.card_id);
    assert_eq!(again.nonce, first.nonce, "one live nonce per stall");
    assert_eq!(again.card_digest, first.card_digest);
    assert!(w.is_held(&wire.tool_use_id));
    // And it can be answered.
    let msg = w.approve_msg(&again, "deny");
    assert_eq!(
        w.run(&msg).await.last().map(|o| o.0),
        Some(ActState::Answered)
    );
}

/// A phone that attaches after the prompt was already held is given its card
/// (the card is not tied to the stall event).
#[tokio::test]
async fn a_device_that_attaches_after_the_prompt_is_held_is_sent_its_card() {
    let mut w = held_world(true, None, None).await;
    let _wire = w.hold_bash("early", "echo early").await;
    w.attach_cards().await;
    let card = w.next_card().await;
    assert!(!card.card_id.is_empty());
}

/// Several outstanding stalls: the device is sent one card per stall, each
/// with its own card id and its own single nonce, all at once (the daemon does
/// not queue them one behind another), and nothing re-issues one of them.
#[tokio::test]
async fn every_outstanding_stall_is_sent_its_own_card_with_its_own_nonce() {
    let mut w = held_world(true, None, None).await;
    w.attach_cards().await;
    // One fixture, two concurrent permission requests from the same turn.
    let request = |id: &str, command: &str| {
        json!({
            "subtype": "can_use_tool", "tool_name": "Bash", "display_name": "Bash",
            "input": { "command": command, "description": "d" },
            "description": "d", "decision_reason_type": "rule", "tool_use_id": id,
        })
    };
    let fixture = json!({
        "description": "two outstanding stalls",
        "tool_uses": [
            { "id": "toolu_a", "name": "Bash", "input": { "command": "echo one", "description": "d" } },
            { "id": "toolu_b", "name": "Bash", "input": { "command": "echo two", "description": "d" } },
        ],
        "requests": [
            { "request": request("toolu_a", "echo one") },
            { "request": request("toolu_b", "echo two") },
        ],
    });
    std::fs::write(
        w.fake.join("fixtures").join("two.json"),
        serde_json::to_string(&fixture).unwrap(),
    )
    .unwrap();
    say(&w.sat, TAG, "please FIXTURE:two");
    let _ = w.app.next_request().await;
    let _ = w.app.next_request().await;

    let mut cards = Vec::new();
    while cards.len() < 2 {
        let card = w.next_card().await;
        if !cards
            .iter()
            .any(|c: &DeviceApprovalCardWire| c.card_id == card.card_id)
        {
            cards.push(card);
        }
    }
    assert_ne!(cards[0].card_id, cards[1].card_id);
    assert_ne!(cards[0].nonce, cards[1].nonce);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let frames = w.phone_record().await;
    let mut seen: std::collections::HashMap<String, Vec<String>> = Default::default();
    for line in frames.lines() {
        if let Ok(ServerMsg::SessionApprovalCard { card, .. }) = serde_json::from_str(line) {
            seen.entry(card.card_id).or_default().push(card.nonce);
        }
    }
    assert_eq!(seen.len(), 2, "{seen:?}");
    // Each stall's card arrived once, with one nonce: an unchanged card is not
    // sent again while it is held.
    assert!(seen.values().all(|nonces| nonces.len() == 1), "{seen:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// an Apple Watch: the card over `POST /v1/watch/attach`, and nothing else
// ═════════════════════════════════════════════════════════════════════════════
//
// One held Bash request carries a canary while three watches ask for the focus's
// attach: one that holds Act and is accepted on the host (eligible), one that
// confirmed Act but is not accepted, and one that does not hold Act. The
// eligible watch also asks for a work-egress host's attach (holding its own
// prompt with the same canary), reads the snapshot, and answers with a Deny.
// The canary may be in exactly one place: the eligible watch's attach answer, in
// the card. The internal end-of-replay marker (`replay_end`) may be on no
// device's wire.

struct WristObserved {
    canary: String,
    eligible_token: String,
    eligible_attach_text: String,
    eligible_attach_frames: Vec<Value>,
    card: DeviceApprovalCardWire,
    /// Every watch's snapshot answer, before the prompt and after it.
    snapshots: Vec<String>,
    /// The eligible watch's answer to its Deny.
    act_responses: Vec<String>,
    no_act_attach_text: String,
    unaccepted_attach_text: String,
    work_attach_text: String,
    /// Every frame any device, phone or peer was sent (never a satellite's
    /// uplink), as JSON, and every HTTP answer the watches were given.
    device_frames: Vec<String>,
    logs: String,
    sat_activity: String,
    primary_activity: String,
}

async fn wrist_scenario() -> WristObserved {
    install_log_capture();
    let canary = make_canary();
    let mut w = World::new().await;
    w.enable_approvals();
    let port = w.primary.ws_port;
    let mut sat_broadcast_rx = w.sat.server.tx.subscribe();
    let mut primary_broadcast_rx = w.primary.server.tx.subscribe();

    let eligible = w.wrist("Apple Watch");
    let unaccepted = w.wrist("Apple Watch 2");
    let no_act = w.wrist("Apple Watch 3");
    w.grant_wrist(&eligible).await;
    w.confirm_wrist_act(&unaccepted).await;

    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain_primary = w.primary.unix(vec![], false).await;
    let mut plain_sat = Rig::unix_at(&w.sat.socket, vec![]).await;

    // A work satellite with a prompt of its own that carries the same canary.
    let work = join_with(&w.primary, "wk", Egress::Work, true, &Opts::default()).await;
    let mut work_app = App::connect(&work.socket).await;
    let work_fake = spawn_fake_session(&work, "cody-w");
    open_registry(&work, &[("cody-w", "/code/blog")]);
    let _work_guard = SatelliteSessions(Arc::clone(&work.session_mgr));

    // The phone attaches for cards too, so what it is sent is measured as well.
    attach(&mut w.phone.conn, true).await;
    attach(&mut tcp, true).await;
    w.phone.conn.sync().await;
    tcp.sync().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.phone_record().await;

    let mut http_texts: Vec<String> = Vec::new();
    let mut snapshots: Vec<String> = Vec::new();
    for wr in [&eligible, &unaccepted, &no_act] {
        let text = watch::http_snapshot(port, &wr.token).await.text();
        snapshots.push(text.clone());
        http_texts.push(text);
    }

    // The prompt: a command carrying the canary, held on both satellites.
    let command = format!("echo {canary}");
    let wire = w.hold_bash("canary", &command).await;
    write_fixture(
        &work_fake,
        "canary_w",
        "Bash",
        json!({ "command": command, "description": "d" }),
        None,
    );
    say(&work, "cody-w", "please FIXTURE:canary_w");
    let _work_request = work_app.next_request().await;

    let eligible_attach = w.wrist_attach(&eligible).await;
    let card = eligible_attach
        .card()
        .expect("the eligible watch is sent the card");
    let no_act_attach = w.wrist_attach(&no_act).await;
    let unaccepted_attach = w.wrist_attach(&unaccepted).await;
    let work_attach = wrist_attach_raw(port, &eligible.token, "wk", "cody-w").await;
    for text in [
        eligible_attach.http.text(),
        no_act_attach.http.text(),
        unaccepted_attach.http.text(),
        work_attach.text(),
    ] {
        http_texts.push(text);
    }
    // Everything else gets a moment to (wrongly) arrive.
    tokio::time::sleep(Duration::from_millis(800)).await;
    w.sat.server.broadcast(ServerMsg::Pong);
    w.primary.server.broadcast(ServerMsg::Pong);

    for wr in [&eligible, &unaccepted, &no_act] {
        let text = watch::http_snapshot(port, &wr.token).await.text();
        snapshots.push(text.clone());
        http_texts.push(text);
    }

    // The watch answers (a Deny), so the answer path's logging is in the capture.
    let msg = w.wrist_approve(&eligible, &card, "deny");
    let id = action_id_of(&msg);
    let done = w.wrist_run(&eligible, &msg).await;
    assert_eq!(done.last_for(&id), Some(answered(WRIST, "deny")));
    let act_responses = vec![done.http.text()];
    http_texts.extend(act_responses.clone());

    // What every device and peer was sent.
    let mut device_frames: Vec<String> = http_texts;
    device_frames.extend(w.phone_record().await.lines().map(str::to_owned));
    for c in [&mut tcp, &mut plain_primary, &mut plain_sat] {
        c.sync().await;
        device_frames.extend(json_of(c.take_all()));
        device_frames.extend(c.raw.clone());
    }
    let drain = |rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>| {
        let mut out = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
                Err(TryRecvError::Lagged(_)) => continue,
                Err(_) => return out,
            }
        }
    };
    device_frames.extend(drain(&mut sat_broadcast_rx));
    device_frames.extend(drain(&mut primary_broadcast_rx));
    device_frames.extend(json_of(std::mem::take(&mut w.app.inbox)));
    device_frames.push(serde_json::to_string(&wire).unwrap());

    WristObserved {
        canary,
        eligible_token: eligible.token.clone(),
        eligible_attach_text: eligible_attach.http.text(),
        eligible_attach_frames: eligible_attach.frames.clone(),
        card,
        snapshots,
        act_responses,
        no_act_attach_text: no_act_attach.http.text(),
        unaccepted_attach_text: unaccepted_attach.http.text(),
        work_attach_text: work_attach.text(),
        device_frames,
        logs: captured_logs(),
        sat_activity: raw_log(&sat_log(&w.sat)),
        primary_activity: raw_log(&primary_log(&w.primary)),
    }
}

#[tokio::test]
async fn watch_the_eligible_watchs_attach_carries_the_canary_only_in_its_card() {
    let o = wrist_scenario().await;
    assert!(
        o.eligible_attach_text.contains(&o.canary),
        "the eligible watch was not sent the command"
    );
    let holding: Vec<&Value> = o
        .eligible_attach_frames
        .iter()
        .filter(|f| f.to_string().contains(&o.canary))
        .collect();
    assert!(!holding.is_empty());
    for frame in holding {
        assert_eq!(
            frame["type"], "session_approval_card",
            "the canary in a frame that is not the card: {frame}"
        );
    }
}

#[tokio::test]
async fn watch_no_snapshot_carries_the_canary_or_a_card() {
    let o = wrist_scenario().await;
    assert!(o.snapshots.len() >= 6, "the snapshots were not taken");
    for text in &o.snapshots {
        assert!(!text.contains(&o.canary), "a snapshot quotes the command");
        assert!(
            !text.contains("session_approval_card"),
            "a snapshot holds a card"
        );
    }
}

#[tokio::test]
async fn watch_an_act_answer_carries_no_command_text() {
    let o = wrist_scenario().await;
    for text in &o.act_responses {
        assert!(!text.contains(&o.canary), "{text}");
        assert!(!text.contains("session_approval_card"), "{text}");
    }
}

#[tokio::test]
async fn watch_a_watch_without_act_or_not_accepted_is_sent_neither_the_card_nor_the_canary() {
    let o = wrist_scenario().await;
    for (who, text) in [
        ("a watch without Act", &o.no_act_attach_text),
        (
            "a watch Act has not been accepted for",
            &o.unaccepted_attach_text,
        ),
    ] {
        assert!(!text.contains("session_approval_card"), "{who}: {text}");
        assert!(!text.contains(&o.canary), "{who}: {text}");
    }
}

#[tokio::test]
async fn watch_an_attach_to_a_work_egress_host_carries_neither_the_card_nor_the_canary() {
    let o = wrist_scenario().await;
    assert!(
        !o.work_attach_text.contains("session_approval_card"),
        "{}",
        o.work_attach_text
    );
    assert!(
        !o.work_attach_text.contains(&o.canary),
        "{}",
        o.work_attach_text
    );
}

#[tokio::test]
async fn watch_no_log_line_carries_the_canary_a_nonce_a_digest_or_the_token() {
    let o = wrist_scenario().await;
    assert!(!o.logs.contains(&o.canary), "a log line quotes the command");
    assert!(!o.logs.contains(&o.card.nonce), "a log line quotes a nonce");
    assert!(
        !o.logs.contains(&o.card.card_digest),
        "a log line quotes a digest"
    );
    assert!(
        !o.logs.contains(&o.eligible_token),
        "a log line quotes a token"
    );
}

#[tokio::test]
async fn watch_device_activity_names_the_watch_and_never_holds_the_canary() {
    let o = wrist_scenario().await;
    assert!(!o.sat_activity.contains(&o.canary));
    assert!(!o.primary_activity.contains(&o.canary));
    assert!(
        o.sat_activity.contains("denied_request") && o.sat_activity.contains(WRIST),
        "{}",
        o.sat_activity
    );
}

/// Mutation M13: the satellite's internal end-of-replay marker is an uplink
/// envelope. It is never a frame, so it is on no device's wire, in no snapshot
/// and on no peer's or broadcast channel.
#[tokio::test]
async fn watch_the_end_of_replay_marker_is_on_no_device_peer_snapshot_or_channel() {
    let o = wrist_scenario().await;
    assert!(
        o.device_frames
            .iter()
            .any(|f| f.contains("session_approval_card")),
        "control: the scenario did hand a card to a device"
    );
    for frame in &o.device_frames {
        assert!(
            !frame.contains("replay_end"),
            "the internal marker reached a device or peer: {}",
            frame.chars().take(300).collect::<String>()
        );
    }
}
