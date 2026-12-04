//! Who may SEE a stand-up report: the operator's app and local processes, and
//! nobody else (`docs/standup-reports.md`, "Audience rule").
//!
//! A report is third-party text about the operator's work. `StandupState` and
//! `StandupDay` are `Sensitive`: they are never sent to an unauthenticated TCP
//! peer or a paired device, never published by a satellite's uplink, never
//! admitted by the primary's ingest check, not delivered from the replay ring a
//! resuming client reads, and not in the attach-time snapshot of a network
//! peer; and a network peer's `StandupDayRequest` is refused without reading
//! any file.
//!
//! Same method as `tests/pane_author_audience.rs`: the daemon's real front end
//! (`tests/support/ws_rig.rs`: a Unix socket, the TCP listener and the WebSocket
//! listener of paired devices) says who receives what. The real stand-up source
//! runs over a temp folder holding `f20-log-marker.json` (every text field of
//! it carries `SUMARK-6612`) as today's report, publishing on the rig's own
//! broadcast channel, so the frames are the frames the daemon sends.
//!
//! "Nothing arrived" is proven with a barrier (a frame with no topic broadcast
//! after the one under test, on the same ordered path): once a connection has
//! read it, anything it was going to be sent earlier has been.

#[path = "support/ws_rig.rs"]
mod rig;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use nostromo::data::authored_prs::Clock;
use nostromo::data::standup::day_facts::UnknownDayFacts;
use nostromo::data::standup::wire::StandupDay;
use nostromo::data::standup::{
    install_standup_service, reset_for_test, spawn, StandupDeps, StandupHandle,
};
use nostromo::data::work::credentials::JiraSite;
use nostromo::data::work::WorkResult;
use nostromo::ipc::devices::Egress;
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::peer::{classify_server_msg, may_receive, outbound, PeerTrust, ServerClass};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::ipc::router::{ingest_from_satellite, SatelliteRecord};
use nostromo::ipc::uplink::Forwarder;
use rig::{Conn, Rig};
use serde_json::{json, Value};
use tempfile::TempDir;

const MARKER: &str = "SUMARK-6612";
const TODAY: &str = "2026-12-02";

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

struct Pinned(DateTime<Utc>);

impl Clock for Pinned {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

fn fixture(file: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/standup/reports")
            .join(file),
    )
    .unwrap_or_else(|e| panic!("{file}: {e}"))
}

// ── the daemon under test ─────────────────────────────────────────────────────

/// The process-wide stand-up service is a singleton: tests that install one
/// take turns.
static SERVICE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Net {
    rig: Rig,
    handle: StandupHandle,
    tags: SensitiveTags,
    /// `<home>/.claude/standup-reports`, holding today's marker report.
    dir: std::path::PathBuf,
    _reports_home: TempDir,
    _service: tokio::sync::MutexGuard<'static, ()>,
}

impl Net {
    async fn new() -> Net {
        isolate_home();
        let service = SERVICE.lock().await;
        let rig = Rig::new().await;
        let home = TempDir::new().unwrap();
        let dir = home.path().join(".claude").join("standup-reports");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{TODAY}.json")),
            fixture("f20-log-marker.json"),
        )
        .unwrap();
        // The source publishes on the daemon's own broadcast channel, and
        // follows the daemon's retained-frame republish signal, as nostromd wires it.
        let handle = spawn(StandupDeps {
            dir: dir.clone(),
            broadcast_tx: rig.server.tx.clone(),
            republish_rx: Some(rig.server.subscribe_republish()),
            jira_site: JiraSite::new(
                Some("example.atlassian.net".into()),
                home.path().join("no-credentials.env"),
            ),
            facts: Arc::new(UnknownDayFacts),
            clock: Arc::new(Pinned(
                DateTime::parse_from_rfc3339("2026-12-02T15:50:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            )),
            debounce: Some(Duration::from_millis(40)),
        });
        install_standup_service(handle.clone());
        let tags = rig.session_mgr.lock().unwrap().sensitive_tags();
        let net = Net {
            rig,
            handle,
            tags,
            dir,
            _reports_home: home,
            _service: service,
        };
        // The source has read today's report, and the daemon has numbered its
        // first frame.
        Rig::wait_until("the source to read today's report", || {
            net.handle.state().latest.is_some()
        })
        .await;
        for _ in 0..2000 {
            if net.rig.server.seq().latest(&Topic::Work) >= 1 {
                return net;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the first stand-up frame was never numbered");
    }

    /// The `StandupState` frame the daemon sends for today's marker report.
    fn state_frame(&self) -> ServerMsg {
        let state = self.handle.state();
        assert!(
            serde_json::to_string(&state).unwrap().contains(MARKER),
            "set-up: the state carries the marker"
        );
        ServerMsg::StandupState { state }
    }

    /// The `StandupDay` frame the daemon sends for today.
    async fn day_frame(&self) -> ServerMsg {
        let day: StandupDay = self.handle.day(TODAY).await.expect("today's day");
        assert!(serde_json::to_string(&day).unwrap().contains(MARKER));
        ServerMsg::StandupDay {
            request_id: "audience".into(),
            result: WorkResult::Ok(day),
        }
    }

    async fn frames(&self) -> [(&'static str, ServerMsg); 2] {
        [
            ("standup_state", self.state_frame()),
            ("standup_day", self.day_frame().await),
        ]
    }

    async fn barrier(&self, conn: &mut Conn, label: &str) {
        self.rig.server.broadcast(ServerMsg::Error {
            message: label.to_string(),
        });
        let label = label.to_string();
        conn.next_matching(
            "the barrier frame",
            move |m| matches!(m, ServerMsg::Error { message } if *message == label),
        )
        .await;
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        reset_for_test();
    }
}

fn unique() -> usize {
    static N: AtomicUsize = AtomicUsize::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// One peer of each kind that can be attached to the daemon.
struct Peers {
    /// A Unix peer verified to be the operator's app.
    app: Conn,
    /// Any other local process.
    local: Conn,
    /// An unauthenticated TCP peer.
    tcp: Conn,
    /// A paired device on the WebSocket listener.
    device: Conn,
}

async fn peers(net: &Net) -> Peers {
    let topics = vec![Topic::Work];
    let app = net.rig.unix(topics.clone(), true).await;
    let local = net.rig.unix(topics.clone(), false).await;
    let mut tcp = net.rig.tcp_raw().await;
    tcp.handshake(&[], topics.clone(), false).await;
    let token = net.rig.mint_device(&format!("phone-{}", unique())).token;
    let device = net.rig.device(&token, &[], topics).await;
    Peers {
        app,
        local,
        tcp,
        device,
    }
}

impl Peers {
    async fn settle(&mut self, net: &Net) {
        for (i, conn) in [
            &mut self.app,
            &mut self.local,
            &mut self.tcp,
            &mut self.device,
        ]
        .into_iter()
        .enumerate()
        {
            net.barrier(conn, &format!("settled-{i}-{}", unique()))
                .await;
        }
    }

    fn local_ones(&self) -> [(&'static str, &Conn); 2] {
        [("app", &self.app), ("local", &self.local)]
    }

    fn network_ones(&self) -> [(&'static str, &Conn); 2] {
        [("tcp", &self.tcp), ("device", &self.device)]
    }
}

/// Did the connection read `needle` anywhere on the wire?
fn saw(conn: &Conn, needle: &str) -> bool {
    conn.raw.iter().any(|r| r.contains(needle))
}

/// How many frames of wire type `ty` the connection has read.
fn count_of(conn: &Conn, ty: &str) -> usize {
    conn.raw
        .iter()
        .filter(|r| serde_json::from_str::<Value>(r).is_ok_and(|v| v["type"] == ty))
        .count()
}

/// No stand-up frame of any kind and no trace of the marker.
fn assert_saw_nothing_of_it(kind: &str, conn: &Conn) {
    assert!(!saw(conn, MARKER), "{kind} read the report: {:?}", conn.raw);
    assert!(
        !saw(conn, "sumark") && !saw(conn, "SUMARK"),
        "{kind}: {:?}",
        conn.raw
    );
    for ty in ["standup_state", "standup_day"] {
        assert_eq!(
            count_of(conn, ty),
            0,
            "{kind} was sent a {ty}: {:?}",
            conn.raw
        );
    }
}

// ── (a) per peer, live ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_live_state_and_a_live_day_reach_the_operator_and_no_network_peer() {
    let net = Net::new().await;
    let mut p = peers(&net).await;
    let state_before = count_of(&p.app, "standup_state");

    for (ty, frame) in net.frames().await {
        net.rig.server.broadcast(frame);
        p.settle(&net).await;

        for (kind, conn) in p.local_ones() {
            assert!(
                saw(conn, MARKER),
                "{kind}: the operator's side reads the {ty}"
            );
            assert!(count_of(conn, ty) >= 1, "{kind}: no {ty} frame");
        }
        for (kind, conn) in p.network_ones() {
            assert_saw_nothing_of_it(kind, conn);
        }
    }
    assert!(
        count_of(&p.app, "standup_state") > state_before,
        "the live state frame reached the operator app"
    );
    assert_eq!(count_of(&p.app, "standup_day"), 1);
    assert_eq!(count_of(&p.local, "standup_day"), 1);
}

#[tokio::test]
async fn the_welcome_advertises_the_stand_up_feature_to_the_operator_app() {
    let net = Net::new().await;
    let app = net.rig.unix(vec![Topic::Work], true).await;
    assert!(
        app.features().iter().any(|f| f == "standup_reports_v1"),
        "{:?}",
        app.features()
    );
}

// ── (b) the satellite uplink, (c) the primary's ingest check ──────────────────

#[tokio::test]
async fn a_satellite_uplink_never_publishes_a_state_or_a_day_personal_or_work() {
    let net = Net::new().await;
    for (ty, frame) in net.frames().await {
        for egress in [Egress::Personal, Egress::Work] {
            let mut forwarder = Forwarder::new(
                "kobe".into(),
                egress,
                [7u8; 32],
                net.tags.clone(),
                vec!["admin-portal".into()],
                None,
            );
            assert!(
                forwarder.publish(frame.clone()).is_none(),
                "{egress:?}: published a {ty} live"
            );
            assert!(
                forwarder.republish(frame.clone()).is_none(),
                "{egress:?}: republished a {ty} from a retained copy"
            );
        }
    }
}

#[tokio::test]
async fn the_primary_refuses_a_state_and_a_day_from_a_satellite_personal_or_work() {
    let net = Net::new().await;
    for (ty, frame) in net.frames().await {
        // Neither frame has a `host` field today. A satellite that stamped its
        // own anyway (as a later change that made these host-carrying would) is
        // stamped here by JSON, the way tests/pane_author_audience.rs does it,
        // and must be refused just the same.
        let mut wire = serde_json::to_value(&frame).unwrap();
        wire["host"] = json!("kobe");
        let stamped: ServerMsg = serde_json::from_value(wire).expect("a frame with a host decodes");
        for egress in [Egress::Personal, Egress::Work] {
            let record = SatelliteRecord {
                name: "kobe".into(),
                egress,
            };
            for (what, copy) in [("plain", frame.clone()), ("host-stamped", stamped.clone())] {
                assert!(
                    ingest_from_satellite(&record, copy, &net.tags).is_err(),
                    "{egress:?}: a {what} {ty} was admitted"
                );
            }
        }
    }
}

// ── (d) the replay ring ───────────────────────────────────────────────────────

/// Hello, then Subscribe resuming `topic` after number `after`, then a sync:
/// afterwards the connection holds what the ring replayed.
async fn attach_resuming(conn: &mut Conn, topic: Topic, after: u64, as_app: bool) {
    conn.send(&Conn::hello(&[], as_app)).await;
    let welcome = conn
        .next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
        .await;
    conn.welcome = Some(welcome);
    conn.send(&ClientMsg::Subscribe {
        topics: vec![topic.clone()],
        renders_decisions: false,
        renders_approvals: false,
        capabilities: vec![],
        operator_nonce: None,
        resume: BTreeMap::from([(topic, after)]).into_iter().collect(),
        seq_epoch: None,
    })
    .await;
    conn.sync().await;
}

async fn numbered_upto(net: &Net, topic: &Topic, upto: u64) {
    for _ in 0..2000 {
        if net.rig.server.seq().latest(topic) >= upto {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "{topic:?} was never numbered up to {upto} (it is at {})",
        net.rig.server.seq().latest(topic)
    );
}

#[tokio::test]
async fn a_state_and_a_day_are_in_the_ring_for_a_local_resume_and_never_for_a_tcp_or_device_resume()
{
    let net = Net::new().await;
    let before = net.rig.server.seq().latest(&Topic::Work);
    for (_, frame) in net.frames().await {
        net.rig.server.broadcast(frame);
    }
    numbered_upto(&net, &Topic::Work, before + 2).await;

    let token = net.rig.mint_device("resuming-phone").token;
    let mut device = net.rig.device_raw(&token).await;
    attach_resuming(&mut device, Topic::Work, before, false).await;
    let mut tcp = net.rig.tcp_raw().await;
    attach_resuming(&mut tcp, Topic::Work, before, false).await;
    let mut local = net.rig.unix_raw().await;
    attach_resuming(&mut local, Topic::Work, before, false).await;
    let mut app = net.rig.unix_raw().await;
    attach_resuming(&mut app, Topic::Work, before, true).await;

    for (kind, conn) in [("local", &local), ("app", &app)] {
        assert!(
            count_of(conn, "standup_state") >= 1 && count_of(conn, "standup_day") >= 1,
            "{kind}: a local client is replayed both frames: {:?}",
            conn.raw
        );
        assert!(saw(conn, MARKER), "{kind}");
    }
    for (kind, conn) in [("device", &device), ("tcp", &tcp)] {
        assert_saw_nothing_of_it(kind, conn);
    }
}

// ── (e) the attach snapshot ───────────────────────────────────────────────────

#[tokio::test]
async fn a_client_that_connects_later_is_given_the_retained_state_if_local_and_only_withheld_if_network(
) {
    let net = Net::new().await;
    // The daemon retains the source's frame asynchronously: wait until a local
    // client is handed it.
    let mut app = None;
    for _ in 0..200 {
        let conn = net.rig.unix(vec![Topic::Work], true).await;
        if saw(&conn, MARKER) {
            app = Some(conn);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let app = app.expect("the retained stand-up frame was never replayed to a local client");
    assert!(count_of(&app, "standup_state") >= 1);
    let local = net.rig.unix(vec![Topic::Work], false).await;
    assert!(
        saw(&local, MARKER),
        "any local client is replayed it: {:?}",
        local.raw
    );

    let mut tcp = net.rig.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Work], false).await;
    let token = net.rig.mint_device("late-phone").token;
    let device = net.rig.device(&token, &[], vec![Topic::Work]).await;
    for (kind, conn) in [("tcp", &tcp), ("device", &device)] {
        assert_saw_nothing_of_it(kind, conn);
        assert_eq!(
            count_of(conn, "withheld"),
            1,
            "{kind} is told, once, that the topic is not delivered here: {:?}",
            conn.raw
        );
    }
}

// ── (f) a network peer's day request ──────────────────────────────────────────

async fn request_day(conn: &mut Conn, date: &str) -> WorkResult<StandupDay> {
    let id = rig::request_id();
    conn.send(&ClientMsg::StandupDayRequest {
        request_id: id.clone(),
        date: date.into(),
    })
    .await;
    match conn
        .next_matching(
            "the answer to StandupDayRequest",
            move |m| matches!(m, ServerMsg::StandupDay { request_id, .. } if *request_id == id),
        )
        .await
    {
        ServerMsg::StandupDay { result, .. } => result,
        _ => unreachable!(),
    }
}

fn refusal_code(result: &WorkResult<StandupDay>) -> Option<&str> {
    match result {
        WorkResult::Err(e) => Some(e.code.as_str()),
        WorkResult::Ok(_) => None,
    }
}

#[tokio::test]
async fn a_tcp_or_device_day_request_is_refused_and_no_file_is_read() {
    let net = Net::new().await;
    let mut p = peers(&net).await;
    // A date that has a file, one that has none, and a link to a pipe: the
    // answer is the same for all, and nothing is opened for any of them.
    let fifo = net.dir.join("pipe-target");
    {
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }
    std::os::unix::fs::symlink(&fifo, net.dir.join("2026-12-03.json")).unwrap();
    let reads = net.handle.files_read();

    for (kind, conn) in [("tcp", &mut p.tcp), ("device", &mut p.device)] {
        for date in [TODAY, "2026-12-09", "2026-12-03", "garbage"] {
            let result = request_day(conn, date).await;
            assert_eq!(
                refusal_code(&result),
                Some("requires_secure_connection"),
                "{kind} {date}: {result:?}"
            );
            assert!(!serde_json::to_string(&result).unwrap().contains(MARKER));
        }
    }
    p.settle(&net).await;
    assert_eq!(
        net.handle.files_read(),
        reads,
        "a refused request must not read a file"
    );
    for (kind, conn) in p.network_ones() {
        assert!(!saw(conn, MARKER), "{kind}: {:?}", conn.raw);
    }
}

#[tokio::test]
async fn the_operators_day_request_is_answered_with_the_report_and_reads_the_file() {
    // The control for the refusal above: the same request from the app works.
    let net = Net::new().await;
    let mut app = net.rig.unix(vec![Topic::Work], true).await;
    let reads = net.handle.files_read();
    let result = request_day(&mut app, TODAY).await;
    let WorkResult::Ok(day) = result else {
        panic!("the operator's request was refused: {result:?}");
    };
    assert_eq!(day.date, TODAY);
    assert!(serde_json::to_string(&day).unwrap().contains(MARKER));
    assert!(net.handle.files_read() > reads);
    let none = request_day(&mut app, "2026-12-09").await;
    assert_eq!(refusal_code(&none), Some("unknown_item"));
}

// ── (g) the classification, on its own ────────────────────────────────────────

#[tokio::test]
async fn both_frames_are_sensitive_and_no_network_peer_may_receive_them() {
    let net = Net::new().await;
    let tags = SensitiveTags::in_memory();
    for (ty, frame) in net.frames().await {
        assert!(
            matches!(classify_server_msg(&frame), ServerClass::Sensitive),
            "{ty} is not Sensitive"
        );
        for trust in [PeerTrust::Tcp, PeerTrust::Paired] {
            assert!(!may_receive(trust, &frame, &tags), "{ty} {trust:?}");
            assert!(
                outbound(trust, frame.clone(), &tags).is_none(),
                "{ty} {trust:?}"
            );
        }
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            assert!(may_receive(trust, &frame, &tags), "{ty} {trust:?}");
            assert!(
                outbound(trust, frame.clone(), &tags).is_some(),
                "{ty} {trust:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_network_peers_refusal_of_a_day_request_is_not_itself_withheld() {
    // The one stand-up frame a network peer is sent: the refusal, so that its
    // request is answered. It carries no report.
    let tags = SensitiveTags::in_memory();
    let refusal = ServerMsg::StandupDay {
        request_id: "r".into(),
        result: WorkResult::Err(nostromo::data::work::WorkError::requires_secure_connection()),
    };
    for trust in [PeerTrust::Tcp, PeerTrust::Paired] {
        assert!(may_receive(trust, &refusal, &tags), "{trust:?}");
    }
}
