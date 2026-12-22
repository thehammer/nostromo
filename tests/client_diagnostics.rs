//! A paired iPhone's or iPad's numbers-only performance snapshot, over real
//! sockets, and what the Mac does with it (CD1, `docs/client-diagnostics.md`).
//!
//! * a paired iPhone or iPad's report is judged and kept under the id of the
//!   connection it arrived on, whatever the frame says; the answer goes to that
//!   connection only;
//! * every other peer (a Watch, an Apple TV, an unknown or revoked device, a TCP
//!   peer, another local process, the Mac app, a satellite) stores nothing;
//! * only a local peer may read what was kept, and it never carries a name;
//! * nothing the phone sends as text, in any slot or in any extra key, comes out
//!   of the daemon in any frame or tool output, and nothing reaches the disk.
//!
//! "Nothing stored" over a socket is proven with a barrier: a `Ping` on the same
//! connection, answered after every frame sent before it was handled.

#[path = "support/ws_rig.rs"]
mod rig;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nostromo::ipc::client_diag::{
    dispatch, handle_local, render_text, report_json, ClientDiagOutcome, ClientDiagSnapshot,
    ClientDiagStore, NOTE, NOTE_NO_HUB,
};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::device_hub::{Dispatched, HubCell};
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, RevokedBy};
use nostromo::ipc::peer::{
    classify_server_msg, may_receive, PeerTrust, SensitiveTags, ServerClass,
};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic, FEATURE_CLIENT_DIAGNOSTICS};
use nostromo::ipc::server::Server;
use nostromo::ipc::uplink_redact::redact_for_uplink_metadata;
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;
use nostromo::mcp::state::McpSharedState;
use nostromo::mcp::tools;
use rig::{Conn, Rig};
use serde_json::{json, Value};
use tempfile::TempDir;

const REPORT_FRAME: &str = include_str!("fixtures/client_diag/client-diagnostics-report.json");
const FULL: &str = include_str!("fixtures/client_diag/snapshot-v1.json");
const TOOL: &str = "nostromo.get_client_diagnostics";

// ── helpers ──────────────────────────────────────────────────────────────────

fn full() -> ClientDiagSnapshot {
    serde_json::from_str(FULL).unwrap()
}

/// The Swift fixture's report frame, with its `seq` replaced.
fn report(seq: u32) -> Value {
    let mut v: Value = serde_json::from_str(REPORT_FRAME).unwrap();
    v["seq"] = json!(seq);
    v
}

fn report_msg(seq: u32) -> ClientMsg {
    ClientMsg::ClientDiagnosticsReport {
        seq,
        snapshot: Box::new(full()),
    }
}

fn get_msg(device: Option<&str>, history: bool) -> ClientMsg {
    ClientMsg::ClientDiagnosticsGet {
        request_id: "r1".into(),
        device: device.map(str::to_string),
        history,
    }
}

async fn paired_phone(rig: &Rig, name: &str) -> (Conn, String) {
    let minted = rig.mint_device(name);
    let conn = rig.device(&minted.token, &[], vec![]).await;
    (conn, minted.device_id)
}

async fn ipad(rig: &Rig, name: &str) -> (Conn, String) {
    let r = rig
        .registry
        .redeem(name, DeviceKind::Ipad, None, None)
        .expect("an iPad record");
    let conn = rig.device(&r.token, &[], vec![]).await;
    (conn, r.device_id)
}

fn is_result(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ClientDiagnosticsResult { .. })
}

fn is_resp(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ClientDiagnosticsResp { .. })
}

/// The next `ClientDiagnosticsResult` this connection was sent.
async fn next_result(conn: &mut Conn) -> (u32, ClientDiagOutcome) {
    match conn
        .next_matching("a ClientDiagnosticsResult", is_result)
        .await
    {
        ServerMsg::ClientDiagnosticsResult { seq, outcome } => (seq, outcome),
        _ => unreachable!(),
    }
}

/// Barrier, then everything unread that is an error: the only reply a refused verb gets.
async fn errors_after_barrier(conn: &mut Conn) -> Vec<String> {
    conn.sync().await;
    conn.take_all()
        .into_iter()
        .filter_map(|m| match m {
            ServerMsg::Error { message } => Some(message),
            _ => None,
        })
        .collect()
}

fn has_no_diag_answer(conn: &Conn) -> bool {
    !conn.inbox.iter().any(|m| is_result(m) || is_resp(m))
}

/// The paths of every file below `dir`, relative to it.
fn files_below(dir: &Path) -> BTreeSet<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

fn any_file_contains(dir: &Path, needle: &str) -> bool {
    files_below(dir).iter().any(|rel| {
        std::fs::read(dir.join(rel))
            .map(|bytes| String::from_utf8_lossy(&bytes).contains(needle))
            .unwrap_or(false)
    })
}

// ── a paired phone's report ──────────────────────────────────────────────────

#[tokio::test]
async fn a_paired_iphones_report_is_stored_under_its_device_id_and_answered_stored() {
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "phone-a").await;
    phone.send_text(report(7).to_string()).await;
    let (seq, outcome) = next_result(&mut phone).await;
    assert_eq!((seq, outcome), (7, ClientDiagOutcome::Stored));

    let store = rig.server.client_diag();
    assert_eq!(store.device_ids(), vec![id.clone()]);
    let kept = store.snapshots_of(&id);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].snapshot, full());
}

#[tokio::test]
async fn a_paired_ipad_is_stored_too() {
    let rig = Rig::new().await;
    let (mut pad, id) = ipad(&rig, "pad-a").await;
    pad.send_text(report(1).to_string()).await;
    assert_eq!(next_result(&mut pad).await, (1, ClientDiagOutcome::Stored));
    assert_eq!(rig.server.client_diag().snapshots_of(&id).len(), 1);
}

#[tokio::test]
async fn the_device_is_the_connections_never_the_frames() {
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "phone-b").await;
    let (_other, other_id) = paired_phone(&rig, "phone-c").await;
    let mut frame = report(2);
    frame["device_id"] = json!(other_id);
    frame["host"] = json!("elsewhere");
    frame["device"] = json!(other_id);
    frame["snapshot"]["device_id"] = json!(other_id);
    frame["snapshot"]["host"] = json!("elsewhere");
    frame["snapshot"]["device"]["device_id"] = json!(other_id);
    frame["snapshot"]["device"]["name"] = json!("someone else's phone");
    phone.send_text(frame.to_string()).await;
    assert_eq!(
        next_result(&mut phone).await,
        (2, ClientDiagOutcome::Stored)
    );
    let store = rig.server.client_diag();
    assert_eq!(store.device_ids(), vec![id.clone()]);
    assert!(store.snapshots_of(&other_id).is_empty());
    // The extra keys were discarded, not kept beside the numbers.
    assert_eq!(store.snapshots_of(&id)[0].snapshot, full());
}

#[tokio::test]
async fn the_answer_goes_to_the_reporting_connection_only() {
    let rig = Rig::new().await;
    let (mut reporter, _) = paired_phone(&rig, "phone-d").await;
    let (mut bystander, _) = paired_phone(&rig, "phone-e").await;
    let mut local = rig.unix(vec![Topic::Devices], false).await;
    let mut app = rig.unix(vec![Topic::Devices], true).await;
    reporter.send_text(report(3).to_string()).await;
    next_result(&mut reporter).await;
    for conn in [&mut bystander, &mut local, &mut app] {
        conn.sync().await;
        assert!(has_no_diag_answer(conn), "{:?}", conn.inbox);
    }
}

#[tokio::test]
async fn a_report_that_fails_validation_is_answered_with_why_and_stores_nothing() {
    let rig = Rig::new().await;
    let (mut phone, _) = paired_phone(&rig, "phone-f").await;
    let mut bad_schema = report(1);
    bad_schema["snapshot"]["schema"] = json!(2);
    let mut bad_reason = report(2);
    bad_reason["snapshot"]["reason"] = json!("whenever");
    let mut uneven = report(3);
    uneven["snapshot"]["series"]["renders"] = json!([1, 2, 3]);
    for (frame, want) in [
        (bad_schema, ClientDiagOutcome::UnsupportedSchema),
        (bad_reason, ClientDiagOutcome::Invalid),
        (uneven, ClientDiagOutcome::Invalid),
    ] {
        let seq = frame["seq"].as_u64().unwrap() as u32;
        phone.send_text(frame.to_string()).await;
        assert_eq!(next_result(&mut phone).await, (seq, want));
    }
    assert!(rig.server.client_diag().device_ids().is_empty());
}

#[tokio::test]
async fn a_report_over_32_kib_is_oversize_and_stores_nothing() {
    let rig = Rig::new().await;
    let (mut phone, _) = paired_phone(&rig, "phone-g").await;
    let mut frame = report(4);
    let big: Vec<u64> = vec![u64::from(u32::MAX); 700];
    for key in [
        "hangs_100ms",
        "main_max_ms",
        "keystrokes",
        "key_frame_max_ms",
        "renders",
    ] {
        frame["snapshot"]["series"][key] = json!(big);
    }
    assert!(frame["snapshot"].to_string().len() > 32 * 1024);
    phone.send_text(frame.to_string()).await;
    assert_eq!(
        next_result(&mut phone).await,
        (4, ClientDiagOutcome::Oversize)
    );
    assert!(rig.server.client_diag().device_ids().is_empty());
}

#[tokio::test]
async fn the_fourth_report_in_a_burst_is_rate_limited_over_the_wire() {
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "phone-h").await;
    // The exact arithmetic (burst 3, one more every 20 s) is pinned with injected
    // clocks in the unit tests; the real clock here makes the burst the whole story.
    for seq in 1..=4 {
        phone.send_text(report(seq).to_string()).await;
    }
    let mut outcomes = vec![];
    for _ in 0..4 {
        outcomes.push(next_result(&mut phone).await);
    }
    assert_eq!(
        outcomes,
        vec![
            (1, ClientDiagOutcome::Stored),
            (2, ClientDiagOutcome::Stored),
            (3, ClientDiagOutcome::Stored),
            (4, ClientDiagOutcome::RateLimited),
        ]
    );
    assert_eq!(rig.server.client_diag().snapshots_of(&id).len(), 3);
}

// ── who may not report ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_tcp_peers_report_is_refused_and_stores_nothing() {
    let rig = Rig::new().await;
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Layout], false).await;
    tcp.send_text(report(1).to_string()).await;
    let errors = errors_after_barrier(&mut tcp).await;
    assert!(
        errors
            .iter()
            .any(|m| m.starts_with("requires_secure_connection")),
        "{errors:?}"
    );
    assert!(rig.server.client_diag().device_ids().is_empty());
}

#[tokio::test]
async fn another_local_process_and_the_mac_app_are_told_not_allowed_and_nothing_is_stored() {
    let rig = Rig::new().await;
    for as_app in [false, true] {
        let mut local = rig.unix(vec![Topic::Layout], as_app).await;
        local.send_text(report(5).to_string()).await;
        assert_eq!(
            next_result(&mut local).await,
            (5, ClientDiagOutcome::NotAllowed),
            "as_app={as_app}"
        );
    }
    assert!(rig.server.client_diag().device_ids().is_empty());
}

/// A satellite's uplink socket, enough to send it frames and read what it is sent.
struct RawSat {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl RawSat {
    async fn connect(primary: &Rig, name: &str) -> RawSat {
        use futures::SinkExt;
        use nostromo::ipc::devices::{Egress, SatelliteAdmin};
        use nostromo::ipc::protocol::{HelloRole, PROTOCOL_VERSION};
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        use tokio_tungstenite::tungstenite::http::HeaderValue;
        use tokio_tungstenite::tungstenite::Message;
        let r = primary
            .registry
            .redeem_with_egress(
                name,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Personal),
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
        let (mut ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the upgrade");
        for msg in [
            ClientMsg::Hello {
                capabilities: vec![],
                client_id: "raw-sat".into(),
                protocol_version: PROTOCOL_VERSION,
                client_kind: None,
                client_build: None,
                role: Some(HelloRole::Satellite {
                    host: name.to_string(),
                    egress: Egress::Personal,
                }),
            },
            Conn::subscribe(vec![Topic::Layout]),
        ] {
            ws.send(Message::Text(
                serde_json::to_string(&UplinkFrame::Client { msg }).unwrap(),
            ))
            .await
            .unwrap();
        }
        let host = name.to_string();
        Rig::wait_until("the raw satellite to be admitted", || {
            primary.hub.router().is_connected(&host)
        })
        .await;
        RawSat { ws }
    }

    async fn send(&mut self, msg: ClientMsg) {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        self.ws
            .send(Message::Text(
                serde_json::to_string(&UplinkFrame::Client { msg }).unwrap(),
            ))
            .await
            .unwrap();
    }

    /// Every text frame the primary sends until its refusal of the last verb
    /// (a satellite is not answered a `Ping`, so the refusal is the barrier).
    async fn frames_until_refusal(&mut self) -> Vec<String> {
        use futures::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        let mut seen = vec![];
        let deadline = Instant::now() + rig::READ_TIMEOUT;
        while Instant::now() < deadline {
            let Ok(Some(Ok(Message::Text(t)))) =
                tokio::time::timeout(Duration::from_millis(500), self.ws.next()).await
            else {
                continue;
            };
            let refused = t.contains("requires_secure_connection");
            seen.push(t);
            if refused {
                return seen;
            }
        }
        let kinds: Vec<String> = seen.iter().map(|t| t.chars().take(90).collect()).collect();
        panic!("the report was never refused; saw {kinds:?}");
    }
}

#[tokio::test]
async fn a_satellites_uplink_report_is_not_stored_and_not_answered_as_a_result() {
    let rig = Rig::new().await;
    let mut sat = RawSat::connect(&rig, "sendai").await;
    sat.send(report_msg(1)).await;
    let seen = sat.frames_until_refusal().await;
    assert!(
        !seen.iter().any(|t| t.contains("client_diagnostics_result")),
        "{seen:?}"
    );
    assert!(rig.server.client_diag().device_ids().is_empty());
}

// ── the registry decides who a paired device is ──────────────────────────────

fn registry() -> (TempDir, DeviceRegistry) {
    let dir = TempDir::new().unwrap();
    let reg = DeviceRegistry::load(dir.path().join("devices.json")).expect("a registry");
    (dir, reg)
}

fn dispatch_report(
    reg: Option<&DeviceRegistry>,
    store: &ClientDiagStore,
    trust: PeerTrust,
    device: Option<&str>,
    msg: &ClientMsg,
) -> (Dispatched, Vec<ServerMsg>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handled = dispatch(msg, trust, device, reg, store, &tx, Instant::now());
    let mut sent = vec![];
    while let Ok(m) = rx.try_recv() {
        sent.push(m);
    }
    (handled, sent)
}

fn outcome_of(sent: &[ServerMsg]) -> (u32, ClientDiagOutcome) {
    match sent {
        [ServerMsg::ClientDiagnosticsResult { seq, outcome }] => (*seq, *outcome),
        other => panic!("expected exactly one result, got {other:?}"),
    }
}

#[test]
fn an_active_phone_and_an_active_ipad_in_the_registry_are_stored() {
    let (_dir, reg) = registry();
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let store = ClientDiagStore::new();
        let id = reg
            .redeem(&format!("{kind:?}"), kind, None, None)
            .unwrap()
            .device_id;
        let (handled, sent) = dispatch_report(
            Some(&reg),
            &store,
            PeerTrust::Paired,
            Some(&id),
            &report_msg(9),
        );
        assert_eq!(handled, Dispatched::Handled);
        assert_eq!(outcome_of(&sent), (9, ClientDiagOutcome::Stored));
        assert_eq!(store.snapshots_of(&id).len(), 1, "{kind:?}");
    }
}

#[test]
fn a_watch_an_apple_tv_a_revoked_phone_and_an_unknown_id_are_not_allowed() {
    let (_dir, reg) = registry();
    let watch = reg.redeem_watch(None, true).expect("a watch").device_id;
    let tv = reg
        .redeem_tv("Living Room TV", true)
        .expect("a tv")
        .device_id;
    let revoked = reg
        .redeem("Old phone", DeviceKind::Iphone, None, None)
        .unwrap()
        .device_id;
    reg.revoke(&revoked, RevokedBy::Operator).expect("revoked");
    for (what, id) in [
        ("a watch", watch.as_str()),
        ("an apple tv", tv.as_str()),
        ("a revoked phone", revoked.as_str()),
        ("an id the registry does not hold", "no-such-device"),
    ] {
        let store = ClientDiagStore::new();
        let (handled, sent) = dispatch_report(
            Some(&reg),
            &store,
            PeerTrust::Paired,
            Some(id),
            &report_msg(2),
        );
        assert_eq!(handled, Dispatched::Handled, "{what}");
        assert_eq!(
            outcome_of(&sent),
            (2, ClientDiagOutcome::NotAllowed),
            "{what}"
        );
        assert!(store.device_ids().is_empty(), "{what} stored something");
    }
    // No registry at all: nobody is a known device.
    let store = ClientDiagStore::new();
    let (_, sent) = dispatch_report(None, &store, PeerTrust::Paired, Some("x"), &report_msg(2));
    assert_eq!(outcome_of(&sent), (2, ClientDiagOutcome::NotAllowed));
    assert!(store.device_ids().is_empty());
}

#[test]
fn the_paired_hook_leaves_every_other_peer_and_message_to_the_normal_path() {
    let (_dir, reg) = registry();
    let id = reg
        .redeem("Phone", DeviceKind::Iphone, None, None)
        .unwrap()
        .device_id;
    let store = ClientDiagStore::new();
    let satellite = PeerTrust::Satellite {
        admin: nostromo::ipc::devices::SatelliteAdmin::Full,
    };
    for (trust, device, msg) in [
        (PeerTrust::Tcp, Some(id.as_str()), report_msg(1)),
        (PeerTrust::LocalOther, None, report_msg(1)),
        (PeerTrust::OperatorApp, None, report_msg(1)),
        (satellite, Some(id.as_str()), report_msg(1)),
        // A paired connection with no device id is not a paired device.
        (PeerTrust::Paired, None, report_msg(1)),
        // The read is not a phone's verb: it meets the refusal on the normal path.
        (PeerTrust::Paired, Some(id.as_str()), get_msg(None, false)),
        (PeerTrust::Paired, Some(id.as_str()), ClientMsg::Ping),
    ] {
        let (handled, sent) = dispatch_report(Some(&reg), &store, trust, device, &msg);
        assert_eq!(handled, Dispatched::NotHandled, "{trust:?} {msg:?}");
        assert!(sent.is_empty(), "{trust:?} {msg:?}: {sent:?}");
    }
    assert!(store.device_ids().is_empty());
}

#[test]
fn a_local_peers_report_is_not_allowed_and_a_network_or_paired_peer_is_left_alone() {
    let (_dir, reg) = registry();
    let store = ClientDiagStore::new();
    for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handled = handle_local(
            &report_msg(6),
            trust,
            Some(&reg),
            &store,
            &tx,
            Instant::now(),
        );
        assert_eq!(handled, Dispatched::Handled, "{trust:?}");
        match rx.try_recv() {
            Ok(ServerMsg::ClientDiagnosticsResult { seq: 6, outcome }) => {
                assert_eq!(outcome, ClientDiagOutcome::NotAllowed)
            }
            other => panic!("{trust:?}: {other:?}"),
        }
    }
    assert!(store.device_ids().is_empty());
    for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
        for msg in [report_msg(1), get_msg(None, false)] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let handled = handle_local(&msg, trust, Some(&reg), &store, &tx, Instant::now());
            assert_eq!(handled, Dispatched::NotHandled, "{trust:?} {msg:?}");
            assert!(rx.try_recv().is_err(), "{trust:?} {msg:?} was answered");
        }
    }
    // Any other verb is not this module's.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    assert_eq!(
        handle_local(
            &ClientMsg::Ping,
            PeerTrust::OperatorApp,
            Some(&reg),
            &store,
            &tx,
            Instant::now()
        ),
        Dispatched::NotHandled
    );
    assert!(rx.try_recv().is_err());
}

// ── reading what was kept ────────────────────────────────────────────────────

/// A registry with one named iPhone holding a stored snapshot.
fn seeded() -> (TempDir, DeviceRegistry, ClientDiagStore, String) {
    let (dir, reg) = registry();
    let id = reg
        .redeem("Test Phone Alpha", DeviceKind::Iphone, None, None)
        .unwrap()
        .device_id;
    let store = ClientDiagStore::new();
    store.store(&id, full(), Instant::now());
    (dir, reg, store, id)
}

fn resp_of(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ServerMsg>) -> (String, Value) {
    match rx.try_recv() {
        Ok(ServerMsg::ClientDiagnosticsResp { request_id, report }) => (request_id, report),
        other => panic!("expected a ClientDiagnosticsResp, got {other:?}"),
    }
}

#[test]
fn a_local_read_is_answered_with_the_report_and_the_registrys_kinds_and_never_a_name() {
    let (_dir, reg, store, id) = seeded();
    for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handled = handle_local(
            &get_msg(None, false),
            trust,
            Some(&reg),
            &store,
            &tx,
            Instant::now(),
        );
        assert_eq!(handled, Dispatched::Handled, "{trust:?}");
        let (request_id, report) = resp_of(&mut rx);
        assert_eq!(request_id, "r1");
        assert_eq!(report["note"], NOTE);
        let devices = report["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["device_id"], id.as_str());
        assert_eq!(devices[0]["kind"], "iphone");
        assert!(
            !report.to_string().contains("Test Phone Alpha"),
            "the device's name is the operator's, not a diagnostic"
        );
    }
}

#[test]
fn a_local_read_names_a_device_and_asks_for_history() {
    let (_dir, reg, store, id) = seeded();
    store.store("some-other-device", full(), Instant::now());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    handle_local(
        &get_msg(Some(&id), true),
        PeerTrust::OperatorApp,
        Some(&reg),
        &store,
        &tx,
        Instant::now(),
    );
    let (_, report) = resp_of(&mut rx);
    let devices = report["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{report}");
    assert_eq!(devices[0]["device_id"], id.as_str());
    assert!(devices[0]["history"].is_array());
}

#[test]
fn a_local_read_on_a_daemon_with_no_hub_says_so() {
    let store = ClientDiagStore::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handled = handle_local(
        &get_msg(None, false),
        PeerTrust::LocalOther,
        None,
        &store,
        &tx,
        Instant::now(),
    );
    assert_eq!(handled, Dispatched::Handled);
    let (_, report) = resp_of(&mut rx);
    assert_eq!(report, json!({"devices": [], "note": NOTE_NO_HUB}));
}

#[tokio::test]
async fn a_local_peer_reads_what_a_phone_reported_over_the_sockets() {
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "Test Phone Beta").await;
    phone.send_text(report(1).to_string()).await;
    next_result(&mut phone).await;

    for as_app in [false, true] {
        let mut local = rig.unix(vec![], as_app).await;
        local.send(&get_msg(None, true)).await;
        let resp = local
            .next_matching("a ClientDiagnosticsResp", is_resp)
            .await;
        let ServerMsg::ClientDiagnosticsResp { request_id, report } = resp else {
            unreachable!()
        };
        assert_eq!(request_id, "r1");
        let device = &report["devices"][0];
        assert_eq!(device["device_id"], id.as_str(), "as_app={as_app}");
        assert_eq!(device["kind"], "iphone");
        assert_eq!(
            device["latest"]["snapshot"],
            serde_json::to_value(full()).unwrap()
        );
        assert_eq!(device["history"].as_array().unwrap().len(), 1);
        let raw = local.raw.concat();
        assert!(!raw.contains("Test Phone Beta"), "the name leaked: {raw}");
    }
}

#[tokio::test]
async fn a_paired_phone_and_a_tcp_peer_cannot_read_and_are_never_sent_a_response() {
    let rig = Rig::new().await;
    let (mut reporter, _) = paired_phone(&rig, "phone-i").await;
    reporter.send_text(report(1).to_string()).await;
    next_result(&mut reporter).await;

    let (mut other_phone, _) = paired_phone(&rig, "phone-j").await;
    other_phone.send(&get_msg(None, true)).await;
    let errors = errors_after_barrier(&mut other_phone).await;
    assert!(!errors.is_empty(), "a refused read is told so");

    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Layout], false).await;
    tcp.send(&get_msg(None, true)).await;
    tcp.sync().await;
    let errors: Vec<_> = tcp
        .inbox
        .iter()
        .filter_map(|m| match m {
            ServerMsg::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect();
    assert!(
        errors
            .iter()
            .any(|m| m.starts_with("requires_secure_connection")),
        "{errors:?}"
    );

    // The reporting phone's own read is refused the same way.
    reporter.send(&get_msg(None, false)).await;
    reporter.sync().await;
    for conn in [&other_phone, &tcp, &reporter] {
        assert!(!conn.inbox.iter().any(is_resp), "{:?}", conn.inbox);
        assert!(
            !conn
                .raw
                .iter()
                .any(|t| t.contains("client_diagnostics_resp")),
            "a response reached a peer that may not read"
        );
    }
}

// ── the welcome ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_primary_lists_client_diagnostics_in_its_welcome() {
    let rig = Rig::new().await;
    let (phone, _) = paired_phone(&rig, "phone-k").await;
    let local = rig.unix(vec![], false).await;
    for (what, conn) in [("a paired phone", &phone), ("a local peer", &local)] {
        assert!(
            conn.features()
                .iter()
                .any(|f| f == FEATURE_CLIENT_DIAGNOSTICS),
            "{what}: {:?}",
            conn.features()
        );
    }
    assert_eq!(FEATURE_CLIENT_DIAGNOSTICS, "client_diagnostics_v1");
}

#[tokio::test]
async fn a_daemon_with_no_device_hub_does_not_list_client_diagnostics() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("nohub.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("session-ids.json"),
    )));
    let _server = Server::bind(
        &socket,
        session_mgr,
        tmp.path().join("perri-state"),
        Arc::new(Mutex::new(DecisionRegistry::new())),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind the unix socket");
    let conn = Rig::unix_at(&socket, vec![]).await;
    assert!(
        !conn
            .features()
            .iter()
            .any(|f| f == FEATURE_CLIENT_DIAGNOSTICS),
        "{:?}",
        conn.features()
    );
}

// ── nothing on disk ──────────────────────────────────────────────────────────

#[tokio::test]
async fn what_a_phone_reports_is_kept_in_memory_and_written_nowhere() {
    // A sessions rig owns the process environment: `HOME` is a directory in its temp dir.
    let rig = Rig::with_sessions().await;
    let (mut phone, _) = paired_phone(&rig, "phone-l").await;
    phone.sync().await;
    let before = files_below(rig.tmp.path());

    let marker = "48291731";
    let mut frame = report(1);
    frame["snapshot"]["state"]["memory_footprint_mb"] = json!(48291731);
    for seq in 1..=3 {
        frame["seq"] = json!(seq);
        phone.send_text(frame.to_string()).await;
        assert_eq!(
            next_result(&mut phone).await,
            (seq, ClientDiagOutcome::Stored)
        );
    }
    let mut local = rig.unix(vec![], false).await;
    local.send(&get_msg(None, true)).await;
    local
        .next_matching("a ClientDiagnosticsResp", is_resp)
        .await;
    phone.sync().await;

    assert_eq!(
        files_below(rig.tmp.path()),
        before,
        "a report created or removed a file"
    );
    assert!(
        !any_file_contains(rig.tmp.path(), marker),
        "a reported number was written to disk"
    );
}

// ── the MCP tool ─────────────────────────────────────────────────────────────

async fn call(state: &McpSharedState, args: Option<Value>) -> Value {
    match tools::dispatch(TOOL, args.as_ref(), state, None).await {
        tools::ToolResult::Ok(content) => {
            let text = content[0]["text"].as_str().expect("text content");
            serde_json::from_str(text).expect("a JSON body")
        }
        tools::ToolResult::UnknownTool(n) => panic!("unknown tool {n}"),
        tools::ToolResult::Forbidden(n) => panic!("forbidden {n}"),
        tools::ToolResult::TerminalForbidden { name, .. } => panic!("terminal forbidden {name}"),
    }
}

fn primary_state(rig: &Rig) -> McpSharedState {
    let mut state = McpSharedState::for_test();
    state.device_hub = Some(rig.server.hub_slot());
    state.client_diag = Some(rig.server.client_diag());
    state
}

#[test]
fn the_tool_is_listed_with_its_two_optional_arguments() {
    let descriptors = tools::tool_descriptors();
    let d = descriptors
        .iter()
        .find(|d| d["name"] == TOOL)
        .unwrap_or_else(|| panic!("{TOOL} is not in tool_descriptors()"));
    assert!(!d["description"].as_str().unwrap_or("").is_empty());
    let props = &d["inputSchema"]["properties"];
    assert!(props.get("device").is_some(), "{d}");
    assert!(props.get("history").is_some(), "{d}");
    let required = d["inputSchema"]["required"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(required.is_empty(), "both arguments are optional: {d}");
}

#[tokio::test]
async fn with_no_device_hub_the_tool_reports_no_devices_and_says_why() {
    // A state with no daemon behind it, and one whose hub slot is empty (a satellite).
    let bare = McpSharedState::for_test();
    assert_eq!(
        call(&bare, None).await,
        json!({"devices": [], "note": NOTE_NO_HUB})
    );

    let mut satellite = McpSharedState::for_test();
    satellite.device_hub = Some(Arc::new(HubCell::default()));
    satellite.client_diag = Some(Arc::new(ClientDiagStore::new()));
    assert_eq!(
        call(&satellite, Some(json!({"history": true}))).await,
        json!({"devices": [], "note": NOTE_NO_HUB})
    );
}

#[tokio::test]
async fn on_a_primary_with_nothing_reported_the_tool_reports_no_devices_and_the_ordinary_note() {
    let rig = Rig::new().await;
    let state = primary_state(&rig);
    assert_eq!(
        call(&state, None).await,
        json!({"devices": [], "note": NOTE})
    );
}

#[tokio::test]
async fn the_tool_never_names_a_device_by_its_operator_chosen_name() {
    let rig = Rig::new().await;
    let id = rig
        .registry
        .redeem("MARKER's iPhone", DeviceKind::Iphone, None, None)
        .unwrap()
        .device_id;
    rig.server.client_diag().store(&id, full(), Instant::now());
    let state = primary_state(&rig);

    let out = call(&state, None).await;
    assert_eq!(out["devices"][0]["device_id"], id.as_str());
    assert_eq!(out["devices"][0]["kind"], "iphone");
    for args in [
        None,
        Some(json!({"history": true})),
        Some(json!({"device": id})),
    ] {
        let text = call(&state, args).await.to_string();
        assert!(!text.contains("MARKER"), "the name leaked: {text}");
        assert!(!text.contains("iPhone's"), "the name leaked: {text}");
    }
}

#[tokio::test]
async fn the_tool_restricts_to_one_device_and_returns_at_most_twelve_history_rows_newest_first() {
    let rig = Rig::new().await;
    let a = rig
        .registry
        .redeem("Alpha", DeviceKind::Iphone, None, None)
        .unwrap()
        .device_id;
    let b = rig
        .registry
        .redeem("Beta", DeviceKind::Ipad, None, None)
        .unwrap()
        .device_id;
    let store = rig.server.client_diag();
    let t0 = Instant::now();
    for n in 1..=14u32 {
        let mut s = full();
        s.composer.frame_p95_ms = n;
        store.store(&a, s, t0 + Duration::from_millis(u64::from(n)));
    }
    store.store(&b, full(), t0);
    let state = primary_state(&rig);

    let both = call(&state, None).await;
    assert_eq!(both["devices"].as_array().unwrap().len(), 2);
    assert!(both["devices"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d.get("history").is_none()));

    let one = call(&state, Some(json!({"device": a, "history": true}))).await;
    let devices = one["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["device_id"], a.as_str());
    let history = devices[0]["history"].as_array().unwrap();
    assert_eq!(history.len(), 12);
    let p95s: Vec<u64> = history
        .iter()
        .map(|r| r["composer_p95_ms"].as_u64().unwrap())
        .collect();
    assert_eq!(p95s, (3..=14).rev().collect::<Vec<u64>>(), "newest first");
    assert_eq!(
        devices[0]["latest"]["snapshot"]["composer"]["frame_p95_ms"],
        14
    );

    let nobody = call(&state, Some(json!({"device": "no-such-device"}))).await;
    assert_eq!(nobody["devices"], json!([]));
}

// ── PHI: nothing a phone sends as text comes back out ────────────────────────

const HOST_MARKER: &str = "CLIENTDIAG-MARKER-HOST studio";
const TEXT_MARKER: &str = "Run the tests MARKER";
const EMAIL: &str = "pat.example@example.test";
const ID10: &str = "5551234567";
/// What no output may carry, however it is cased.
const FORBIDDEN: [&str; 5] = [
    "CLIENTDIAG-MARKER-HOST",
    "studio",
    "Run the tests",
    "MARKER",
    "pat.example@example.test",
];

fn poison() -> String {
    format!("{HOST_MARKER} {TEXT_MARKER} {EMAIL} {ID10}")
}

/// `v` (an object) with the four free-text keys a careless client might add.
fn with_extras(mut v: Value, p: &str) -> Value {
    for key in ["text", "tag", "host", "name"] {
        v[key] = json!(p);
    }
    v
}

/// A report frame written by hand: `slot` goes in every string slot of the
/// schema except `reason`, and the poison goes in an unknown key at every level.
fn poisoned_frame(seq: u32, reason: &str, slot: &str, extras: Option<&str>) -> Value {
    let x = |v: Value| match extras {
        Some(p) => with_extras(v, p),
        None => v,
    };
    let snapshot = x(json!({
        "schema": 1,
        "reason": reason,
        "window_s": 60,
        "bucket_s": 5,
        "app": x(json!({"version": slot, "build": slot, "commit": slot, "dirty": false})),
        "os": x(json!({"family": slot, "version": slot})),
        "device": x(json!({"model": slot})),
        "state": x(json!({"thermal": slot, "low_power": false, "memory_footprint_mb": 300,
                          "memory_available_mb": 2000, "foreground_s": 60})),
        "main_thread": x(json!({"probes": 100, "hangs_100ms": 1, "hangs_250ms": 0,
                                "max_ms": 120, "p50_ms": 4, "p95_ms": 30})),
        "composer": x(json!({"keystrokes": 20, "frame_p50_ms": 10, "frame_p95_ms": 60,
                             "frame_max_ms": 90, "update_p95_ms": 5, "update_max_ms": 9})),
        "renders": [x(json!({"view": slot, "count": 5, "peak_per_s": 3, "mean_per_s_x10": 12}))],
        "series": x(json!({"hangs_100ms": [0, 1, 0], "main_max_ms": [0, 5, 0],
                           "keystrokes": [0, 3, 0], "key_frame_max_ms": [0, 9, 0],
                           "renders": [1, 2, 1]})),
        "metrickit": x(json!({"period_h": 24, "hang_count": null, "hang_max_ms": null,
                              "hang_total_ms": null, "cpu_time_s": null, "launch_p50_ms": null,
                              "resume_p50_ms": null, "scroll_hitch_ms_per_s": null})),
    }));
    x(json!({"type": "client_diagnostics_report", "seq": seq, "snapshot": snapshot}))
}

fn assert_no_marker(what: &str, text: &str) {
    let lower = text.to_lowercase();
    for m in FORBIDDEN {
        assert!(
            !lower.contains(&m.to_lowercase()),
            "{what} carries {m:?}: {text}"
        );
    }
}

/// `text` with the commit's own value taken out: the one slot where a 10-digit
/// number is allowed to survive (`docs/client-diagnostics.md`, "Commit exception").
fn without_the_commit(text: &str) -> String {
    text.replace(&format!("\"commit\":\"{ID10}\""), "\"commit\":\"-\"")
}

/// Every outgoing frame of a connection that is a diagnostics answer, as raw text.
fn diag_frames(conn: &Conn) -> Vec<String> {
    conn.raw
        .iter()
        .filter(|t| t.contains("\"type\":\"client_diagnostics_"))
        .cloned()
        .collect()
}

/// Every diagnostics answer `conn` was sent is `LocalOnly`: no network peer may
/// receive it and the uplink redaction drops it.
fn frames_stay_local(conn: &Conn) {
    let key = [7u8; 32];
    let msgs: Vec<ServerMsg> = diag_frames(conn)
        .iter()
        .map(|t| serde_json::from_str(t).expect("a ServerMsg"))
        .collect();
    assert!(!msgs.is_empty(), "no diagnostics frame to check");
    for msg in msgs {
        assert!(is_result(&msg) || is_resp(&msg), "{msg:?}");
        assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly, "{msg:?}");
        assert!(
            !may_receive(PeerTrust::Tcp, &msg, &SensitiveTags::in_memory()),
            "a network peer may receive {msg:?}"
        );
        assert!(
            redact_for_uplink_metadata(msg.clone(), &key, &SensitiveTags::in_memory()).is_none(),
            "{msg:?} survived the uplink redaction"
        );
    }
}

#[tokio::test]
async fn text_planted_in_every_slot_and_extra_key_is_refused_when_it_is_the_reason_and_kept_out_otherwise(
) {
    use nostromo::sensitive_text::{scan, GuardConfig};
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "phone-m").await;
    let mut local = rig.unix(vec![], false).await;
    let p = poison();

    // (a) Every slot poisoned, the reason too: an unknown reason is invalid.
    phone
        .send_text(poisoned_frame(1, &p, &p, Some(&p)).to_string())
        .await;
    assert_eq!(
        next_result(&mut phone).await,
        (1, ClientDiagOutcome::Invalid)
    );
    let store = rig.server.client_diag();
    assert!(
        store.snapshots_of(&id).is_empty(),
        "a refused report was kept"
    );

    // (b) The reason valid, every other slot poisoned: stored, and nothing comes out.
    phone
        .send_text(poisoned_frame(2, "manual", &p, Some(&p)).to_string())
        .await;
    assert_eq!(
        next_result(&mut phone).await,
        (2, ClientDiagOutcome::Stored)
    );
    let kept = store.snapshots_of(&id);
    assert_eq!(kept.len(), 1);

    let stored = serde_json::to_string(&kept[0].snapshot).unwrap();
    assert_no_marker("the stored snapshot", &stored);
    assert!(
        !stored.contains(ID10),
        "the id-like string was kept: {stored}"
    );

    let report = report_json(
        &store,
        &|d| rig.registry.kind_of(d),
        &|_| true,
        None,
        true,
        Instant::now(),
    );
    let json_out = serde_json::to_string_pretty(&report).unwrap();
    assert_no_marker("the --json value", &json_out);
    assert!(!json_out.contains(ID10), "{json_out}");
    let text_out = render_text(&report);
    assert_no_marker("the CLI text", &text_out);
    assert!(!text_out.contains(ID10), "{text_out}");

    let state = primary_state(&rig);
    let tool_out = call(&state, Some(json!({"history": true})))
        .await
        .to_string();
    assert_no_marker("the MCP tool output", &tool_out);
    assert!(!tool_out.contains(ID10), "{tool_out}");

    local.send(&get_msg(None, true)).await;
    local
        .next_matching("a ClientDiagnosticsResp", is_resp)
        .await;
    for t in diag_frames(&local).into_iter().chain(diag_frames(&phone)) {
        assert_no_marker("a diagnostics frame", &t);
        assert!(!t.contains(ID10), "{t}");
    }
    assert!(!diag_frames(&phone).is_empty() && !diag_frames(&local).is_empty());

    // Belt and braces: none of the words that come out looks sensitive.
    let mut words = vec![];
    fn leaves(v: &Value, key: &str, out: &mut Vec<String>) {
        match v {
            Value::String(s) if key != "device_id" => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| leaves(x, key, out)),
            Value::Object(m) => m.iter().for_each(|(k, x)| leaves(x, k, out)),
            _ => {}
        }
    }
    leaves(&report, "", &mut words);
    for w in words {
        assert!(
            scan(&w, &GuardConfig::default()).is_empty(),
            "{w:?} looks sensitive"
        );
    }

    // The answers never leave this Mac and no network peer is sent them.
    frames_stay_local(&phone);
    frames_stay_local(&local);
}

#[tokio::test]
async fn a_ten_digit_number_in_every_slot_survives_only_as_the_commit() {
    let rig = Rig::new().await;
    let (mut phone, id) = paired_phone(&rig, "phone-n").await;
    let mut local = rig.unix(vec![], false).await;

    phone
        .send_text(poisoned_frame(1, "manual", ID10, None).to_string())
        .await;
    assert_eq!(
        next_result(&mut phone).await,
        (1, ClientDiagOutcome::Stored)
    );
    let store = rig.server.client_diag();
    let stored = serde_json::to_string(&store.snapshots_of(&id)[0].snapshot).unwrap();
    assert!(!without_the_commit(&stored).contains(ID10), "{stored}");

    let report = report_json(
        &store,
        &|d| rig.registry.kind_of(d),
        &|_| true,
        None,
        true,
        Instant::now(),
    );
    let json_out = serde_json::to_string(&report).unwrap();
    assert!(!without_the_commit(&json_out).contains(ID10), "{json_out}");
    // The CLI shows at most seven characters of a commit.
    assert!(!render_text(&report).contains(ID10));

    let state = primary_state(&rig);
    let tool_out = call(&state, None).await.to_string();
    assert!(!without_the_commit(&tool_out).contains(ID10), "{tool_out}");

    local.send(&get_msg(None, false)).await;
    local
        .next_matching("a ClientDiagnosticsResp", is_resp)
        .await;
    for t in diag_frames(&local).into_iter().chain(diag_frames(&phone)) {
        assert!(!without_the_commit(&t).contains(ID10), "{t}");
    }
}
