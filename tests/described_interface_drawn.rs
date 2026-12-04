//! A renderer's report that it drew a version of a described interface
//! (A2UI adoption PRD, Observe), over real sockets.
//!
//! * a paired device at the default (non-Act) tier, with no grant, may report,
//!   and it is recorded under the daemon's own device id whatever the frame says;
//! * an unauthenticated TCP peer is refused and nothing is recorded; a local
//!   process that is not the Mac app is ignored; the Mac app is recorded under
//!   its window id;
//! * a report about content the device may not receive is dropped without a reply;
//! * a flood from one device is bounded and neither it nor another device is
//!   locked out;
//! * a closed connection takes its rows with it.
//!
//! "Nothing recorded" is proven with a barrier: a `Ping` on the same connection,
//! answered after every frame sent before it was handled.

#[path = "support/ws_rig.rs"]
mod rig;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{ClientMsg, PaneAuthor, ServerMsg, Topic};
use rig::{Conn, Rig};
use serde_json::json;

const TAG: &str = "notes-1";
const PANE: &str = "notes";

struct Net {
    rig: Rig,
    panes: Arc<Mutex<PaneRegistry>>,
    tags: SensitiveTags,
    version: u64,
}

async fn net() -> Net {
    net_with(false).await
}

/// A daemon whose `notes-1` focus holds a kept described interface.
async fn net_with(local_only: bool) -> Net {
    let rig = Rig::new().await;
    let mut reg = PaneRegistry::in_memory();
    reg.init_focus(TAG);
    reg.create_pane(TAG, PANE, SplitPosition::Right, "repl")
        .unwrap();
    let by = PaneAuthor {
        tag: TAG.into(),
        local_only,
    };
    reg.store_agent_snapshot(TAG, PANE, json!({ "SECRET-VALUE": 1 }), &by)
        .unwrap();
    let version = reg.agent_content_for(TAG, PANE).unwrap().version;
    let panes = Arc::new(Mutex::new(reg));
    rig.session_mgr.lock().unwrap().configure_mcp_bridge(
        Arc::clone(&panes),
        rig.tmp.path().join("mcp.sock"),
        rig.tmp.path().join("mcp.json"),
    );
    let tags = rig.session_mgr.lock().unwrap().sensitive_tags();
    Net {
        rig,
        panes,
        tags,
        version,
    }
}

impl Net {
    fn rows(&self) -> Vec<(String, u64, u32)> {
        self.panes
            .lock()
            .unwrap()
            .interface_reports_for_tag(TAG)
            .into_iter()
            .map(|r| (r.renderer, r.version, r.errors))
            .collect()
    }

    fn report(&self, window: &str, errors: u32) -> ClientMsg {
        ClientMsg::DescribedInterfaceDrawn {
            tag: TAG.into(),
            pane_id: PANE.into(),
            window_id: window.into(),
            version: self.version,
            errors,
        }
    }

    async fn device(&self, name: &str) -> (Conn, String) {
        let minted = self.rig.mint_device(name);
        let conn = self
            .rig
            .device(&minted.token, &[], vec![Topic::Layout])
            .await;
        (conn, minted.device_id)
    }
}

/// Answers to what the test sent: errors, the only reply a refused verb gets.
/// (Broadcasts the connection is subscribed to are not answers.)
fn replies(conn: &mut Conn) -> Vec<ServerMsg> {
    conn.take_all()
        .into_iter()
        .filter(|m| matches!(m, ServerMsg::Error { .. }))
        .collect()
}

#[tokio::test]
async fn a_paired_device_with_no_grant_is_recorded_under_its_own_device_id() {
    let net = net().await;
    let (mut phone, id) = net.device("phone-a").await;
    phone.send(&net.report("main", 0)).await;
    phone.sync().await;
    assert_eq!(
        net.rows(),
        vec![(format!("device:{id}/main"), net.version, 0)]
    );
    assert!(replies(&mut phone).is_empty(), "no reply to a report");
}

#[tokio::test]
async fn a_frame_cannot_choose_the_identity_it_is_recorded_under() {
    let net = net().await;
    let (mut phone, id) = net.device("phone-b").await;
    let (_other, other_id) = net.device("phone-c").await;
    // The window id tries to name another device and another renderer.
    for window in [
        format!("device:{other_id}:main"),
        "0".to_string(),
        "device:evil:x".to_string(),
    ] {
        phone.send(&net.report(&window, 0)).await;
    }
    phone.sync().await;
    let rows = net.rows();
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (renderer, _, _) in &rows {
        assert!(
            renderer.starts_with(&format!("device:{id}/")),
            "recorded as {renderer}"
        );
    }
    assert!(rows
        .iter()
        .all(|(r, _, _)| !r.starts_with(&format!("device:{other_id}/"))));
}

#[tokio::test]
async fn a_tcp_peers_report_is_refused_and_not_recorded() {
    let net = net().await;
    let mut tcp = net.rig.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Layout], false).await;
    tcp.send(&net.report("0", 0)).await;
    tcp.sync().await;
    let refusals: Vec<_> = replies(&mut tcp)
        .into_iter()
        .filter(|m| {
            matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
        })
        .collect();
    assert_eq!(refusals.len(), 1);
    assert!(net.rows().is_empty());
}

#[tokio::test]
async fn another_local_process_is_ignored_and_the_mac_app_is_recorded_by_window() {
    let net = net().await;
    let mut local = net.rig.unix(vec![Topic::Layout], false).await;
    local.send(&net.report("7", 0)).await;
    local.sync().await;
    assert!(net.rows().is_empty());
    assert!(replies(&mut local).is_empty(), "ignored without a reply");

    let mut app = net.rig.unix(vec![Topic::Layout], true).await;
    app.send(&net.report("0", 0)).await;
    app.sync().await;
    assert_eq!(net.rows(), vec![("0".to_string(), net.version, 0)]);
    assert!(replies(&mut app).is_empty());
}

#[tokio::test]
async fn a_device_report_about_local_only_content_is_not_recorded_and_gets_no_reply() {
    let net = net_with(true).await;
    let (mut phone, _) = net.device("phone-d").await;
    phone.send(&net.report("main", 0)).await;
    phone.sync().await;
    assert!(net.rows().is_empty());
    assert!(replies(&mut phone).is_empty());
}

#[tokio::test]
async fn a_device_report_about_a_sensitive_focus_is_not_recorded_and_gets_no_reply() {
    let net = net().await;
    net.tags.mark_tag(TAG);
    let (mut phone, _) = net.device("phone-e").await;
    phone.send(&net.report("main", 0)).await;
    phone.sync().await;
    assert!(net.rows().is_empty());
    assert!(replies(&mut phone).is_empty());
}

#[tokio::test]
async fn a_flood_from_one_device_is_bounded_and_serves_everyone() {
    let net = net().await;
    let (mut flooder, id) = net.device("phone-flood").await;
    let (mut other, other_id) = net.device("phone-calm").await;
    // The exact burst (120) and refill (20 a second) arithmetic is pinned by the
    // unit tests in `drawn_reports` with injected `Instant`s. Here the daemon
    // uses the real clock, so nothing below depends on how fast the sends run.
    for i in 0..500u32 {
        flooder.send(&net.report("main", i)).await;
    }
    flooder.sync().await; // the daemon still answers the flooder's Ping
    let rows = net.rows();
    assert_eq!(rows.len(), 1);
    // Each report carries its index; any 120 recorded include an index >= 119.
    let last_recorded = rows[0].2;
    assert!(
        last_recorded >= 119,
        "the burst of 120 is honoured, the last recorded carrying errors={last_recorded}"
    );
    assert!(replies(&mut flooder).is_empty());

    other.send(&net.report("main", 0)).await;
    other.sync().await;
    let rows = net.rows();
    assert!(rows
        .iter()
        .any(|(r, _, _)| *r == format!("device:{other_id}/main")));
    assert!(rows
        .iter()
        .any(|(r, _, _)| *r == format!("device:{id}/main")));

    // The flood is bounded at any speed: the daemon dropped at least one report,
    // and says so once for the device, naming it and what was dropped, with no content.
    let logs = rig::captured_logs();
    let warned: Vec<&str> = logs
        .lines()
        .filter(|l| l.contains("reports dropped") && l.contains(&format!("device:{id}")))
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("rate_limited") && warned[0].contains("dropped="));
    assert!(!warned[0].contains("SECRET-VALUE"));
}

#[tokio::test]
async fn a_closed_connection_takes_its_rows_with_it() {
    let net = net().await;
    let (mut phone, _) = net.device("phone-f").await;
    let (mut stays, stays_id) = net.device("phone-g").await;
    phone.send(&net.report("main", 0)).await;
    phone.sync().await;
    stays.send(&net.report("main", 0)).await;
    stays.sync().await;
    assert_eq!(net.rows().len(), 2);
    drop(phone);
    Rig::wait_until("the closed device's row to go", || net.rows().len() == 1).await;
    assert_eq!(net.rows()[0].0, format!("device:{stays_id}/main"));
}

// ── the golden frame ──────────────────────────────────────────────────────────

#[test]
fn the_golden_frame_is_what_serde_writes() {
    let msg = ClientMsg::DescribedInterfaceDrawn {
        tag: "notes-1".into(),
        pane_id: "notes".into(),
        window_id: "0".into(),
        version: 12,
        errors: 0,
    };
    let mut want = serde_json::to_string_pretty(&msg).unwrap();
    want.push('\n');
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/a2ui/client-described-interface-drawn.json");
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path:?}: {e}; generate it with UPDATE_GOLDEN=1"));
    assert_eq!(have, want, "regenerate with UPDATE_GOLDEN=1 and review");
    let value: serde_json::Value = serde_json::from_str(&have).unwrap();
    assert_eq!(
        value,
        json!({"type":"described_interface_drawn","tag":"notes-1","pane_id":"notes",
               "window_id":"0","version":12,"errors":0})
    );
    let back: ClientMsg = serde_json::from_str(&have).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), value);
}

// ── the warning is rate limited per renderer ──────────────────────────────────

#[test]
fn the_abuse_warning_is_once_a_minute_per_identity_with_the_dropped_count() {
    use nostromo::ipc::drawn_reports::{DrawnDrop, DrawnReports};
    use std::time::{Duration, Instant};

    rig::install_log_capture();
    let mut reports = DrawnReports::default();
    let t0 = Instant::now();
    for _ in 0..5 {
        reports.note_drop(
            "device:warn-a",
            "device:warn-a/\"main\"",
            DrawnDrop::RateLimited,
            t0,
        );
    }
    reports.note_drop(
        "device:warn-b",
        "device:warn-b/\"main\"",
        DrawnDrop::Oversize,
        t0,
    );
    // Inside the minute: silent. A reason that is not abuse is never logged.
    reports.note_drop(
        "device:warn-a",
        "device:warn-a/\"main\"",
        DrawnDrop::Oversize,
        t0 + Duration::from_secs(59),
    );
    reports.note_drop(
        "device:warn-a",
        "device:warn-a/\"main\"",
        DrawnDrop::UnknownPane,
        t0 + Duration::from_secs(70),
    );
    // Past it, the first drop warns again with the count since the last warning.
    reports.note_drop(
        "device:warn-a",
        "device:warn-a/\"main\"",
        DrawnDrop::TooManyRows,
        t0 + Duration::from_secs(61),
    );

    let logs = rig::captured_logs();
    let of = |who: &str| -> Vec<String> {
        logs.lines()
            .filter(|l| l.contains("reports dropped") && l.contains(who))
            .map(str::to_string)
            .collect()
    };
    let a = of("device:warn-a");
    assert_eq!(a.len(), 2, "{a:?}");
    assert!(
        a[0].contains("dropped=1") && a[0].contains("rate_limited"),
        "{}",
        a[0]
    );
    assert!(
        a[1].contains("dropped=6") && a[1].contains("too_many_rows"),
        "{}",
        a[1]
    );
    assert_eq!(of("device:warn-b").len(), 1);
}
