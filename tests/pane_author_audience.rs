//! Who may SEE what an agent wrote into a pane: the stricter of the pane's
//! focus and the AUTHOR's focus (A2UI PRD rule T7), over real sockets.
//!
//! `tests/pane_own_focus.rs` covers who may WRITE where. Here the operator's
//! `[qa] allow_cross_focus_pane_writes` is on where a test needs an author to
//! write into a focus that is not its own (the situation that could leak: a
//! sensitive session putting its content into an ordinary focus's pane), and
//! the daemon's own front end (`tests/support/ws_rig.rs`: a Unix socket, the
//! unauthenticated TCP listener and the WebSocket listener of paired devices)
//! says who receives it.
//!
//! * A sensitive author's content reaches the operator's app and any local
//!   process, and never a paired device, an unauthenticated TCP peer, a
//!   satellite's uplink or the primary's ingest check; not live, not in the
//!   attach replay of a bound pane, not in the sequence ring a resume reads.
//! * The same write by an ordinary author in the same ordinary focus does reach
//!   a device and a TCP peer (so the filter is what withholds the first, not a
//!   dead channel).
//! * An ordinary author writing into a sensitive focus is withheld from every
//!   network peer, as it always was.
//! * The classification is stamped when the content is sent and does not relax
//!   when the author's focus later becomes ordinary; one that becomes
//!   sensitive later is withheld on replay.
//! * Perri's tools keep working across focuses and stamp their caller.
//!
//! Synchronisation: "nothing arrived" is proven with a barrier, a frame with no
//! topic broadcast after the write on the same ordered path (as in
//! `tests/seq_resume.rs`): once a connection has read it, anything it was going
//! to be sent earlier has been.

#[path = "support/ws_rig.rs"]
mod rig;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::Egress;
use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::peer::{classify_server_msg, may_receive, outbound, PeerTrust, SensitiveTags};
use nostromo::ipc::protocol::{ClientMsg, PaneAuthor, PaneContentWire, ServerMsg, Topic};
use nostromo::ipc::router::{ingest_from_satellite, SatelliteRecord};
use nostromo::ipc::uplink::Forwarder;
use nostromo::mcp::pane_sources::{
    repaint_bound_panes, run_pane_source_broadcaster, McpPaneContentProvider,
};
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, PerriDaemonState};
use rig::{Conn, Rig};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

/// Content a sensitive session wrote. It must reach no network peer.
const SECRET: &str = "AUDIENCE-SECRET-4410";
/// The one source every bound pane here uses: a seeded PR queue, no network.
const QUEUE_TITLE: &str = "AUDIENCE-QUEUE-TITLE-88";

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

// ── the daemon under test ─────────────────────────────────────────────────────

/// The rig's real daemon front end, with an MCP state wired to the SAME
/// broadcast channel, session manager (so the same sensitive tags) and pane
/// content provider: what an agent's tool call does is what the sockets show.
struct Net {
    rig: Rig,
    state: McpSharedState,
    tags: SensitiveTags,
    panes: Arc<Mutex<PaneRegistry>>,
    queue_tx: watch::Sender<Option<nostromo::data::perri_queue::PrQueueSnapshot>>,
}

/// A PR queue with one PR, whose title tells snapshots apart on the wire.
fn queue_titled(title: &str) -> nostromo::data::perri_queue::PrQueueSnapshot {
    serde_json::from_value(json!({
        "generated_at": null,
        "items": [{ "repo": "acme/web", "number": 42, "title": title, "author": "alice",
                    "bucket": "requested", "ci_state": "success", "url": "https://example.com/42" }],
        "stale": false,
        "error": null,
    }))
    .unwrap()
}

async fn net(allow_cross_focus: bool) -> Net {
    net_with(
        PaneWritePolicy {
            allow_cross_focus,
            ..Default::default()
        },
        PaneRegistry::in_memory(),
    )
    .await
}

/// A daemon with `policy`, over `registry` (a store-backed one to model a restart).
async fn net_with(policy: PaneWritePolicy, registry: PaneRegistry) -> Net {
    isolate_home();
    let rig = Rig::new().await;
    let panes = Arc::new(Mutex::new(registry));
    let backend = DaemonMcpBackend {
        pane_registry: Arc::clone(&panes),
        session_mgr: Arc::clone(&rig.session_mgr),
        broadcast_tx: rig.server.tx.clone(),
        perri: PerriDaemonState {
            state_dir: Some(rig.tmp.path().join("perri-pins")),
            settle_timeout: Duration::from_millis(100),
            ..Default::default()
        },
        decisions: Arc::new(Mutex::new(DecisionRegistry::default())),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: policy,
        visuals: Default::default(),
    };
    let mut state = McpSharedState::for_daemon(backend);
    let (queue_tx, queue_rx) = watch::channel(Some(queue_titled(QUEUE_TITLE)));
    state.perri_queue_rx = queue_rx;
    // What the daemon registers, so an attaching client is replayed its panes.
    rig.session_mgr
        .lock()
        .unwrap()
        .configure_pane_content_provider(Arc::new(McpPaneContentProvider(state.clone())));
    let tags = rig.session_mgr.lock().unwrap().sensitive_tags();
    Net {
        rig,
        state,
        tags,
        panes,
        queue_tx,
    }
}

impl Net {
    /// A focus with a `notes` pane beside the REPL.
    fn seed(&self, tag: &str) {
        let mut reg = self.panes.lock().unwrap();
        reg.init_focus(tag);
        reg.create_pane(tag, "notes", SplitPosition::Right, "repl")
            .unwrap();
    }

    async fn call(&self, caller: &str, tool: &str, args: Value) -> Value {
        match dispatch(tool, Some(&args), &self.state, Some(caller)).await {
            ToolResult::Ok(content) => {
                serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
            }
            _ => panic!("{tool} was refused by the dispatcher"),
        }
    }

    /// `caller` writes `text` into `target`'s `notes` pane.
    async fn write(&self, caller: &str, target: &str, text: &str) {
        let out = self
            .call(
                caller,
                "nostromo.set_pane_content",
                json!({ "view_id": target, "pane_id": "notes",
                        "content": { "type": "text", "text": text } }),
            )
            .await;
        assert_eq!(out["ok"], true, "{out}");
    }

    /// `caller` binds `target`'s `notes` pane to the queue source.
    async fn bind(&self, caller: &str, target: &str) {
        let out = self
            .call(
                caller,
                "nostromo.refresh_pane_content",
                json!({ "view_id": target, "pane_id": "notes", "source": "perri.list_pr_queue" }),
            )
            .await;
        assert_eq!(out["ok"], true, "{out}");
    }

    fn mark_sensitive(&self, tag: &str) {
        self.tags.mark_tag(tag);
    }

    /// Have `conn` read a frame sent after everything published so far.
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
    static N: AtomicUsize = AtomicUsize::new(0);
    let topics = vec![Topic::Layout];
    let app = net.rig.unix(topics.clone(), true).await;
    let local = net.rig.unix(topics.clone(), false).await;
    let mut tcp = net.rig.tcp_raw().await;
    tcp.handshake(&[], topics.clone(), false).await;
    let token = net
        .rig
        .mint_device(&format!("phone-{}", N.fetch_add(1, Ordering::SeqCst)))
        .token;
    let device = net.rig.device(&token, &[], topics).await;
    Peers {
        app,
        local,
        tcp,
        device,
    }
}

impl Peers {
    /// Everything published so far has been read by every peer.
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

fn unique() -> usize {
    static N: AtomicUsize = AtomicUsize::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// Did the connection read `needle` anywhere on the wire?
fn saw(conn: &Conn, needle: &str) -> bool {
    conn.raw.iter().any(|r| r.contains(needle))
}

/// The `pane_content` frames the connection read for `tag`, as JSON.
fn pane_content_for(conn: &Conn, tag: &str) -> Vec<Value> {
    conn.raw
        .iter()
        .map(|r| serde_json::from_str::<Value>(r).unwrap())
        .filter(|v| v["type"] == "pane_content" && v["tag"] == tag)
        .collect()
}

fn assert_local_sees(p: &Peers, needle: &str, what: &str) {
    for (kind, conn) in p.local_ones() {
        assert!(saw(conn, needle), "{kind} peer should have received {what}");
    }
}

fn assert_network_does_not_see(p: &Peers, needle: &str, what: &str) {
    for (kind, conn) in p.network_ones() {
        assert!(
            !saw(conn, needle),
            "{what} reached a {kind} peer: {:?}",
            conn.raw
        );
    }
}

// ── live delivery ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_sensitive_sessions_content_in_an_ordinary_focus_reaches_the_operator_and_no_network_peer(
) {
    let net = net(true).await;
    net.seed("aud-ordinary");
    net.mark_sensitive("aud-sensitive");
    let mut p = peers(&net).await;

    net.write("aud-sensitive", "aud-ordinary", SECRET).await;
    p.settle(&net).await;

    assert_local_sees(&p, SECRET, "the content");
    for (kind, conn) in p.local_ones() {
        let frames = pane_content_for(conn, "aud-ordinary");
        assert_eq!(frames.len(), 1, "{kind}: {frames:?}");
        assert_eq!(
            frames[0]["author"],
            json!({ "tag": "aud-sensitive", "local_only": true }),
            "{kind}"
        );
    }
    assert_network_does_not_see(&p, SECRET, "a sensitive author's content");
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: not even the frame, let alone its content"
        );
    }
}

#[tokio::test]
async fn the_same_write_by_an_ordinary_session_in_the_same_ordinary_focus_reaches_every_peer() {
    let net = net(true).await;
    net.seed("aud-ordinary");
    let mut p = peers(&net).await;

    net.write("aud-plain", "aud-ordinary", SECRET).await;
    p.settle(&net).await;

    assert_local_sees(&p, SECRET, "the content");
    for (kind, conn) in p.network_ones() {
        let frames = pane_content_for(conn, "aud-ordinary");
        assert_eq!(frames.len(), 1, "{kind}: the control must be delivered");
        assert_eq!(
            frames[0]["author"],
            json!({ "tag": "aud-plain", "local_only": false }),
            "{kind}"
        );
        assert!(saw(conn, SECRET), "{kind}");
    }
}

#[tokio::test]
async fn an_ordinary_sessions_content_in_a_sensitive_focus_reaches_the_operator_and_no_network_peer(
) {
    let net = net(true).await;
    net.seed("aud-secret-focus");
    net.mark_sensitive("aud-secret-focus");
    let mut p = peers(&net).await;

    net.write("aud-plain", "aud-secret-focus", SECRET).await;
    p.settle(&net).await;

    assert_local_sees(&p, SECRET, "the content");
    assert_network_does_not_see(&p, SECRET, "content in a sensitive focus");
}

#[tokio::test]
async fn a_sensitive_coordinators_pr_content_in_perris_focus_is_withheld_from_the_network_and_an_ordinary_ones_is_not(
) {
    // `highlights` cross-focus is a QA-flag-only write now; with it on, rule 3
    // still decides who may see what it put there.
    let net = net(true).await;
    // Perri's own focus, set up by Perri itself (own focus: no flag needed).
    net.panes.lock().unwrap().get_or_init("perri");
    let out = net
        .call(
            "perri",
            "nostromo.apply_layout",
            json!({ "name": "perri-standard" }),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
    let mut p = peers(&net).await;
    let load = |text: &'static str| json!({ "number": 42, "repo": "acme/web", "highlights": text, "view_id": "perri" });

    // Control: an ordinary coordinator's highlights reach the network.
    let out = net
        .call(
            "coordinator",
            "perri.load_pr",
            load("COORDINATOR-HIGHLIGHT-ONE"),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
    p.settle(&net).await;
    assert_local_sees(&p, "COORDINATOR-HIGHLIGHT-ONE", "the highlights");
    for (kind, conn) in p.network_ones() {
        assert!(saw(conn, "COORDINATOR-HIGHLIGHT-ONE"), "{kind}: control");
    }

    // The coordinator's focus turns sensitive: what it loads stays home.
    net.mark_sensitive("coordinator");
    let out = net
        .call(
            "coordinator",
            "perri.load_pr",
            load("COORDINATOR-HIGHLIGHT-TWO"),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
    p.settle(&net).await;
    assert_local_sees(&p, "COORDINATOR-HIGHLIGHT-TWO", "the highlights");
    assert_network_does_not_see(
        &p,
        "COORDINATOR-HIGHLIGHT-TWO",
        "a sensitive coordinator's PR content",
    );
}

// ── the satellite uplink and the primary's ingest check ──────────────────────

/// The frame the daemon broadcast for a sensitive author's write.
async fn sensitive_authors_frame(net: &Net) -> ServerMsg {
    net.seed("aud-ordinary");
    net.mark_sensitive("aud-sensitive");
    let mut rx: broadcast::Receiver<ServerMsg> = net.rig.server.tx.subscribe();
    net.write("aud-sensitive", "aud-ordinary", SECRET).await;
    loop {
        match rx.try_recv() {
            Ok(m @ ServerMsg::PaneContent { .. }) => return m,
            Ok(_) => {}
            Err(e) => panic!("no pane content was broadcast: {e}"),
        }
    }
}

#[tokio::test]
async fn a_sensitive_authors_frame_is_never_published_by_a_satellite_uplink_personal_or_work() {
    let net = net(true).await;
    let frame = sensitive_authors_frame(&net).await;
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
            "{egress:?}: published live"
        );
        assert!(
            forwarder.republish(frame.clone()).is_none(),
            "{egress:?}: republished from a retained copy"
        );
    }
}

#[tokio::test]
async fn the_primary_refuses_a_sensitive_authors_frame_from_a_satellite_personal_or_work() {
    let net = net(true).await;
    let frame = sensitive_authors_frame(&net).await;
    // A satellite that stamped its own host on the frame, as a later change
    // that made pane content host-carrying would.
    let mut wire = serde_json::to_value(&frame).unwrap();
    wire["host"] = json!("kobe");
    let stamped: ServerMsg = serde_json::from_value(wire).expect("a frame with a host decodes");
    for egress in [Egress::Personal, Egress::Work] {
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress,
        };
        for copy in [frame.clone(), stamped.clone()] {
            assert!(
                ingest_from_satellite(&record, copy, &net.tags).is_err(),
                "{egress:?}: a sensitive author's pane content was admitted"
            );
        }
    }
}

// ── delivery to a client that connects later ──────────────────────────────────

#[tokio::test]
async fn a_pane_a_sensitive_author_bound_is_not_replayed_to_a_device_or_tcp_peer_that_connects_later(
) {
    let net = net(true).await;
    net.seed("aud-ordinary");
    net.seed("aud-ordinary-2");
    net.mark_sensitive("aud-sensitive");
    // The sensitive author binds a pane of an ordinary focus to the queue;
    // an ordinary author does the same in another focus (the control).
    net.bind("aud-sensitive", "aud-ordinary").await;
    net.bind("aud-plain", "aud-ordinary-2").await;

    let p = peers(&net).await;

    for (kind, conn) in p.local_ones() {
        assert_eq!(
            pane_content_for(conn, "aud-ordinary").len(),
            1,
            "{kind}: the operator is replayed the bound pane"
        );
        assert!(saw(conn, QUEUE_TITLE), "{kind}");
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: replayed a pane a sensitive author bound: {:?}",
            conn.raw
        );
        assert_eq!(
            pane_content_for(conn, "aud-ordinary-2").len(),
            1,
            "{kind}: control: the replay of an ordinary author's pane is delivered"
        );
    }
}

#[tokio::test]
async fn a_pane_a_sensitive_author_bound_in_a_sensitive_focus_is_not_replayed_to_the_network_either(
) {
    let net = net(true).await;
    net.seed("aud-secret-focus");
    net.mark_sensitive("aud-secret-focus");
    net.bind("aud-plain", "aud-secret-focus").await;
    let p = peers(&net).await;
    for (kind, conn) in p.local_ones() {
        assert_eq!(
            pane_content_for(conn, "aud-secret-focus").len(),
            1,
            "{kind}"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-secret-focus").is_empty(),
            "{kind}: {:?}",
            conn.raw
        );
    }
}

#[tokio::test]
async fn a_stamped_local_only_pane_stays_unreplayed_after_the_authors_focus_becomes_ordinary() {
    let net = net(true).await;
    net.seed("aud-ordinary");
    // The author's focus is sensitive only while it writes.
    let hold = net.tags.hold_sensitive("aud-held");
    net.bind("aud-held", "aud-ordinary").await;
    drop(hold);
    assert!(
        !net.tags.tag_is_sensitive("aud-held"),
        "set-up: the author's focus is ordinary now"
    );

    let p = peers(&net).await;

    for (kind, conn) in p.local_ones() {
        assert_eq!(pane_content_for(conn, "aud-ordinary").len(), 1, "{kind}");
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: the stored classification was relaxed: {:?}",
            conn.raw
        );
    }
}

#[tokio::test]
async fn an_author_that_became_sensitive_after_binding_a_pane_is_withheld_from_the_network_on_replay(
) {
    let net = net(true).await;
    net.seed("aud-ordinary");
    net.bind("aud-late", "aud-ordinary").await; // ordinary when it wrote
    net.mark_sensitive("aud-late");

    let p = peers(&net).await;

    for (kind, conn) in p.local_ones() {
        assert_eq!(pane_content_for(conn, "aud-ordinary").len(), 1, "{kind}");
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: {:?}",
            conn.raw
        );
    }
}

// ── repaints of a bound pane: the live broadcaster and the startup repaint ───

const REPAINTED: &str = "AUDIENCE-REPAINTED-TITLE-31";

/// Two ordinary focuses with a pane bound to the queue: one by a sensitive
/// author (`aud-ordinary`), one by an ordinary author (`aud-ordinary-2`, the
/// control), and a peer of each kind attached afterwards.
async fn bound_panes_and_peers(net: &Net) -> Peers {
    net.seed("aud-ordinary");
    net.seed("aud-ordinary-2");
    net.mark_sensitive("aud-sensitive");
    net.bind("aud-sensitive", "aud-ordinary").await;
    net.bind("aud-plain", "aud-ordinary-2").await;
    peers(net).await
}

fn assert_repaint_audience(p: &Peers) {
    for (kind, conn) in p.local_ones() {
        let frames = pane_content_for(conn, "aud-ordinary");
        let last = frames.last().unwrap_or_else(|| panic!("{kind}: no frames"));
        assert!(last.to_string().contains(REPAINTED), "{kind}: {last}");
        assert_eq!(
            last["author"],
            json!({ "tag": "aud-sensitive", "local_only": true }),
            "{kind}: the repaint names its author"
        );
    }
    for (kind, conn) in p.network_ones() {
        for frame in pane_content_for(conn, "aud-ordinary") {
            assert!(
                !frame.to_string().contains(REPAINTED),
                "{kind}: a repaint of a sensitive author's pane reached the network: {frame}"
            );
        }
        let control = pane_content_for(conn, "aud-ordinary-2");
        assert!(
            control
                .last()
                .is_some_and(|f| f.to_string().contains(REPAINTED)),
            "{kind}: control: an ordinary author's pane is repainted for the network: {control:?}"
        );
    }
}

#[tokio::test]
async fn the_live_source_repaint_of_a_pane_a_sensitive_author_bound_names_its_author_and_stays_off_the_network(
) {
    let net = net(true).await;
    let mut p = bound_panes_and_peers(&net).await;
    let broadcaster = tokio::spawn(run_pane_source_broadcaster(
        net.state.clone(),
        net.state.perri_queue_rx.clone(),
        net.state.perri_pr_rx.clone(),
    ));

    net.queue_tx.send(Some(queue_titled(REPAINTED))).unwrap();
    // Wait for the operator's app to be repainted, then for every peer to have
    // read what was published with it.
    for conn in [&mut p.app, &mut p.local] {
        conn.next_matching("the repaint of the sensitive author's pane", |m| {
            matches!(m, ServerMsg::PaneContent { tag, .. } if tag == "aud-ordinary")
                && format!("{m:?}").contains(REPAINTED)
        })
        .await;
    }
    p.settle(&net).await;
    broadcaster.abort();

    assert_repaint_audience(&p);
}

#[tokio::test]
async fn the_startup_repaint_of_a_pane_a_sensitive_author_bound_names_its_author_and_stays_off_the_network(
) {
    let net = net(true).await;
    let mut p = bound_panes_and_peers(&net).await;
    // The source moved while the daemon was down; it repaints every bound pane once.
    net.queue_tx.send(Some(queue_titled(REPAINTED))).unwrap();

    repaint_bound_panes(&net.state);
    p.settle(&net).await;

    assert_repaint_audience(&p);
}

// ── the author stored with a binding survives what stores it ─────────────────

fn focus_meta(tag: &str, path: &str) -> nostromo::ipc::protocol::FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": tag, "agent_name": "cody",
        "is_built_in": false, "project_path": path,
    }))
    .unwrap()
}

/// Did any network peer read a `pane_content` frame for `tag` carrying `needle`?
fn network_saw_repaint(p: &Peers, tag: &str, pane: &str, needle: &str) -> bool {
    p.network_ones().iter().any(|(_, conn)| {
        pane_content_for(conn, tag)
            .iter()
            .any(|f| f["pane_id"] == pane && f.to_string().contains(needle))
    })
}

/// The `author` of the last frame for `tag`/`pane` carrying `needle` that
/// BOTH local peers read (they must agree), `None` if some local peer read none.
fn local_repaint_author(p: &Peers, tag: &str, pane: &str, needle: &str) -> Option<Value> {
    let mut found: Option<Value> = None;
    for (kind, conn) in p.local_ones() {
        let frame = pane_content_for(conn, tag)
            .into_iter()
            .rfind(|f| f["pane_id"] == pane && f.to_string().contains(needle))?;
        let author = frame.get("author").cloned().unwrap_or(Value::Null);
        if let Some(prev) = &found {
            assert_eq!(*prev, author, "{kind} read a different author");
        }
        found = Some(author);
    }
    found
}

/// Publish a new queue title and repaint every bound pane once, as a daemon
/// restart does, then have every peer read all of it.
async fn repaint_everything(net: &Net, p: &mut Peers) {
    net.queue_tx.send(Some(queue_titled(REPAINTED))).unwrap();
    repaint_bound_panes(&net.state);
    p.settle(net).await;
}

#[tokio::test]
async fn a_local_only_stamp_saved_in_the_pane_store_survives_a_daemon_restart_and_the_repaint_stays_off_the_network(
) {
    let store = TempDir::new().unwrap();
    let path = store.path().join("panes.json");
    {
        // The daemon before the restart: a sensitive author and an ordinary
        // one bound a pane each; the sensitive author's focus is ordinary again
        // by the time the daemon comes back (nothing marks it sensitive below).
        let mut before = PaneRegistry::with_store_path(path.clone());
        for tag in ["aud-ordinary", "aud-ordinary-2"] {
            before.init_focus(tag);
            before
                .create_pane(tag, "notes", SplitPosition::Right, "repl")
                .unwrap();
        }
        let by = |tag: &str, local_only: bool| {
            Some(PaneAuthor {
                tag: tag.into(),
                local_only,
            })
        };
        before.bind_source_authored(
            "aud-ordinary",
            "notes",
            "perri.list_pr_queue",
            None,
            by("aud-sensitive", true),
        );
        before.bind_source_authored(
            "aud-ordinary-2",
            "notes",
            "perri.list_pr_queue",
            None,
            by("aud-plain", false),
        );
    } // dropped: only the file is left

    let after = PaneRegistry::with_store_path(path);
    assert_eq!(
        after
            .binding_for("aud-ordinary", "notes")
            .and_then(|b| b.author.clone()),
        Some(PaneAuthor {
            tag: "aud-sensitive".into(),
            local_only: true
        }),
        "the stamp is in what the store read back"
    );

    let net = net_with(PaneWritePolicy::default(), after).await;
    let mut p = peers(&net).await;
    repaint_everything(&net, &mut p).await;

    assert_repaint_audience(&p);
}

/// `caller` shows the review queue in `target` through `nostromo.show`.
async fn show_queue(net: &Net, caller: &str, target: &str) {
    let out = net
        .call(
            caller,
            "nostromo.show",
            json!({ "type": "review_queue", "view_id": target }),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
}

/// What `show` bound, repainted: the author is named and the network never
/// reads it, while an ordinary author's `show` in an ordinary focus is read.
async fn assert_show_repaint_is_local_only(net: &Net, author_tag: &str) {
    net.panes.lock().unwrap().init_focus("aud-shown");
    net.panes.lock().unwrap().init_focus("aud-shown-2");
    show_queue(net, author_tag, "aud-shown").await;
    let mut p = peers(net).await;
    repaint_everything(net, &mut p).await;

    assert_eq!(
        local_repaint_author(&p, "aud-shown", "queue", REPAINTED),
        Some(json!({ "tag": author_tag, "local_only": true })),
        "the repaint of a pane `show` bound names its author"
    );
    assert!(
        !network_saw_repaint(&p, "aud-shown", "queue", REPAINTED),
        "the repaint of a pane `show` bound reached the network: {:?}",
        p.network_ones().map(|(k, c)| (k, &c.raw)).to_vec()
    );
}

#[tokio::test]
async fn a_pane_show_bound_for_a_sensitive_author_is_repainted_locally_and_never_to_the_network() {
    let net = net(true).await;
    net.mark_sensitive("aud-sensitive");
    assert_show_repaint_is_local_only(&net, "aud-sensitive").await;

    // Control: an ordinary author's show in an ordinary focus is repainted
    // for the network, so what withheld the first is the stamp.
    net.panes.lock().unwrap().init_focus("aud-shown-2");
    show_queue(&net, "aud-plain", "aud-shown-2").await;
    let mut p = peers(&net).await;
    repaint_everything(&net, &mut p).await;
    assert!(
        network_saw_repaint(&p, "aud-shown-2", "queue", REPAINTED),
        "control: an ordinary author's pane is repainted for the network"
    );
}

#[tokio::test]
async fn a_pane_show_bound_for_a_phi_scoped_author_is_repainted_locally_and_never_to_the_network() {
    let net = net_with(
        PaneWritePolicy {
            allow_cross_focus: true,
            phi_repos: vec!["admin-portal".into()],
            ..Default::default()
        },
        PaneRegistry::in_memory(),
    )
    .await;
    net.rig
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_meta("aud-phi", "/code/admin-portal")]);
    assert_show_repaint_is_local_only(&net, "aud-phi").await;
}

#[tokio::test]
async fn a_pane_show_bound_on_a_work_egress_host_is_repainted_locally_and_never_to_the_network() {
    let net = net_with(
        PaneWritePolicy {
            work_egress: true,
            ..Default::default()
        },
        PaneRegistry::in_memory(),
    )
    .await;
    // Its own focus: no QA flag needed.
    net.panes.lock().unwrap().init_focus("aud-work");
    show_queue(&net, "aud-work", "aud-work").await;
    let mut p = peers(&net).await;
    repaint_everything(&net, &mut p).await;

    assert_eq!(
        local_repaint_author(&p, "aud-work", "queue", REPAINTED),
        Some(json!({ "tag": "aud-work", "local_only": true }))
    );
    assert!(!network_saw_repaint(&p, "aud-work", "queue", REPAINTED));
}

#[tokio::test]
async fn a_pane_show_bound_by_an_author_who_later_became_ordinary_stays_off_the_network() {
    let net = net(true).await;
    net.panes.lock().unwrap().init_focus("aud-shown");
    let hold = net.tags.hold_sensitive("aud-held");
    show_queue(&net, "aud-held", "aud-shown").await;
    drop(hold);
    assert!(
        !net.tags.tag_is_sensitive("aud-held"),
        "sanity: ordinary again"
    );

    let mut p = peers(&net).await;
    repaint_everything(&net, &mut p).await;

    assert_eq!(
        local_repaint_author(&p, "aud-shown", "queue", REPAINTED),
        Some(json!({ "tag": "aud-held", "local_only": true })),
        "the stamp from when it bound the pane"
    );
    assert!(!network_saw_repaint(&p, "aud-shown", "queue", REPAINTED));
}

// ── Perri's pins bind their author: the repaint that follows stays local ─────

/// A Perri focus with the standard layout, set up by Perri itself.
async fn perri_focus_named(net: &Net, tag: &str) {
    net.panes.lock().unwrap().get_or_init(tag);
    let out = net
        .call(
            tag,
            "nostromo.apply_layout",
            json!({ "name": "perri-standard" }),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
}

/// Repaint every bound pane and have each peer read all of it. The PR panes
/// (`diff`) and the queue pane have no distinctive text here, so the audience
/// is judged by whether a frame for that pane reached the peer at all after
/// the peer attached.
async fn repaint_perri(net: &Net, p: &mut Peers) {
    repaint_bound_panes(&net.state);
    p.settle(net).await;
}

fn network_read_pane(p: &Peers, tag: &str, pane: &str) -> bool {
    p.network_ones().iter().any(|(_, c)| {
        pane_content_for(c, tag)
            .iter()
            .any(|f| f["pane_id"] == pane)
    })
}

#[tokio::test]
async fn after_a_sensitive_coordinator_loads_a_pr_the_bound_live_repaint_stays_off_the_network() {
    let net = net(false).await;
    perri_focus_named(&net, "perri").await;
    perri_focus_named(&net, "perri-ordinary").await;
    net.mark_sensitive("coordinator");

    for (caller, view) in [
        ("coordinator", "perri"),
        ("coordinator-plain", "perri-ordinary"),
    ] {
        let out = net
            .call(
                caller,
                "perri.load_pr",
                json!({ "number": 42, "repo": "acme/web", "view_id": view }),
            )
            .await;
        assert_eq!(out["ok"], true, "{out}");
    }
    let mut p = peers(&net).await;
    repaint_perri(&net, &mut p).await;

    for (kind, conn) in p.local_ones() {
        let frames: Vec<_> = pane_content_for(conn, "perri")
            .into_iter()
            .filter(|f| f["pane_id"] == "diff")
            .collect();
        assert!(!frames.is_empty(), "{kind}: the operator sees the pane");
        for f in frames {
            assert_eq!(
                f["author"],
                json!({ "tag": "coordinator", "local_only": true }),
                "{kind}: the repaint of the bound pane names the sensitive coordinator"
            );
        }
    }
    assert!(
        !network_read_pane(&p, "perri", "diff"),
        "the repaint of a pane a sensitive coordinator loaded reached the network"
    );
    assert!(
        network_read_pane(&p, "perri-ordinary", "diff"),
        "control: an ordinary coordinator's load is repainted for the network"
    );
}

#[tokio::test]
async fn after_a_sensitive_coordinator_clears_the_pr_the_bound_queue_repaint_stays_off_the_network()
{
    let net = net(false).await;
    perri_focus_named(&net, "perri").await;
    perri_focus_named(&net, "perri-ordinary").await;
    net.mark_sensitive("coordinator");

    for (caller, view) in [
        ("coordinator", "perri"),
        ("coordinator-plain", "perri-ordinary"),
    ] {
        let out = net
            .call(caller, "perri.clear_current_pr", json!({ "view_id": view }))
            .await;
        assert_eq!(out["ok"], true, "{out}");
    }
    let mut p = peers(&net).await;
    repaint_perri(&net, &mut p).await;

    for (kind, conn) in p.local_ones() {
        let frames: Vec<_> = pane_content_for(conn, "perri")
            .into_iter()
            .filter(|f| f["pane_id"] == "queue")
            .collect();
        assert!(!frames.is_empty(), "{kind}: the operator sees the pane");
        for f in frames {
            assert_eq!(
                f["author"],
                json!({ "tag": "coordinator", "local_only": true }),
                "{kind}"
            );
        }
    }
    assert!(
        !network_read_pane(&p, "perri", "queue"),
        "the repaint of the queue a sensitive coordinator re-bound reached the network"
    );
    assert!(
        network_read_pane(&p, "perri-ordinary", "queue"),
        "control: an ordinary coordinator's clear is repainted for the network"
    );
}

// ── the replay ring a resuming client reads ───────────────────────────────────

/// Hello, then Subscribe resuming `topic` after number `after`, then a sync:
/// afterwards the connection holds what the ring replayed.
async fn attach_resuming(conn: &mut Conn, topic: Topic, after: u64) {
    conn.send(&Conn::hello(&[], false)).await;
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

/// Wait (bounded) until the sequencer has numbered `topic` up to `upto`.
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
async fn a_sensitive_authors_frame_is_not_in_what_a_resuming_device_or_tcp_peer_is_replayed() {
    let net = net(true).await;
    net.seed("aud-ordinary");
    net.mark_sensitive("aud-sensitive");
    let before = net.rig.server.seq().latest(&Topic::Layout);

    net.write("aud-sensitive", "aud-ordinary", SECRET).await;
    net.write("aud-plain", "aud-ordinary", "CONTROL-IN-THE-RING")
        .await;
    numbered_upto(&net, &Topic::Layout, before + 2).await;

    let token = net.rig.mint_device("resuming-phone").token;
    let mut device = net.rig.device_raw(&token).await;
    attach_resuming(&mut device, Topic::Layout, before).await;
    let mut tcp = net.rig.tcp_raw().await;
    attach_resuming(&mut tcp, Topic::Layout, before).await;
    let mut app = net.rig.unix_raw().await;
    attach_resuming(&mut app, Topic::Layout, before).await;

    for (kind, conn) in [("device", &device), ("tcp", &tcp)] {
        assert!(
            saw(conn, "CONTROL-IN-THE-RING"),
            "{kind}: control: the ring replays what a network peer may have"
        );
        assert!(
            !saw(conn, SECRET),
            "{kind}: the ring handed over a sensitive author's frame: {:?}",
            conn.raw
        );
    }
    assert!(saw(&app, SECRET), "a local client is replayed both");
    assert!(saw(&app, "CONTROL-IN-THE-RING"));
}

#[tokio::test]
async fn a_frame_stamped_local_only_stays_out_of_the_ring_replay_after_the_authors_focus_becomes_ordinary(
) {
    let net = net(true).await;
    net.seed("aud-ordinary");
    let before = net.rig.server.seq().latest(&Topic::Layout);
    let hold = net.tags.hold_sensitive("aud-held");
    net.write("aud-held", "aud-ordinary", SECRET).await;
    drop(hold);
    numbered_upto(&net, &Topic::Layout, before + 1).await;

    let token = net.rig.mint_device("resuming-phone").token;
    let mut device = net.rig.device_raw(&token).await;
    attach_resuming(&mut device, Topic::Layout, before).await;
    assert!(!saw(&device, SECRET), "{:?}", device.raw);
    let mut app = net.rig.unix_raw().await;
    attach_resuming(&mut app, Topic::Layout, before).await;
    assert!(saw(&app, SECRET), "a local client is replayed it");
}

// ── what a frame's stamp means to the peer filter, on its own ────────────────

fn frame(pane_tag: &str, author: Option<(&str, bool)>) -> ServerMsg {
    ServerMsg::PaneContent {
        tag: pane_tag.into(),
        pane_id: "notes".into(),
        content: PaneContentWire::Text {
            text: SECRET.into(),
        },
        freshness: None,
        address: None,
        author: author.map(|(tag, local_only)| PaneAuthor {
            tag: tag.into(),
            local_only,
        }),
    }
}

const NETWORK: [PeerTrust; 2] = [PeerTrust::Tcp, PeerTrust::Paired];
const LOCAL: [PeerTrust; 2] = [PeerTrust::OperatorApp, PeerTrust::LocalOther];

#[test]
fn a_frame_stamped_local_only_is_withheld_from_network_peers_even_when_no_tag_is_sensitive_today() {
    let tags = SensitiveTags::in_memory();
    let stamped = frame("ordinary-pane", Some(("ordinary-author", true)));
    assert!(matches!(
        classify_server_msg(&stamped),
        nostromo::ipc::peer::ServerClass::LocalOnly
    ));
    for trust in NETWORK {
        assert!(!may_receive(trust, &stamped, &tags), "{trust:?}");
        assert!(
            outbound(trust, stamped.clone(), &tags).is_none(),
            "{trust:?}"
        );
    }
    for trust in LOCAL {
        assert!(
            outbound(trust, stamped.clone(), &tags).is_some(),
            "{trust:?}"
        );
    }
    // Control: the same frame stamped ordinary is delivered everywhere.
    let ordinary = frame("ordinary-pane", Some(("ordinary-author", false)));
    for trust in NETWORK.into_iter().chain(LOCAL) {
        assert!(
            outbound(trust, ordinary.clone(), &tags).is_some(),
            "{trust:?}"
        );
    }
}

#[test]
fn a_stamped_local_only_frame_stays_withheld_after_the_authors_focus_stops_being_sensitive() {
    let tags = SensitiveTags::in_memory();
    let stamped = frame("ordinary-pane", Some(("released-author", true)));
    {
        let _hold = tags.hold_sensitive("released-author");
        for trust in NETWORK {
            assert!(!may_receive(trust, &stamped, &tags), "{trust:?} while held");
        }
    }
    assert!(
        !tags.tag_is_sensitive("released-author"),
        "set-up: released"
    );
    for trust in NETWORK {
        assert!(
            !may_receive(trust, &stamped, &tags),
            "{trust:?} after release"
        );
        assert!(
            outbound(trust, stamped.clone(), &tags).is_none(),
            "{trust:?}"
        );
    }
}

#[test]
fn a_frame_stamped_ordinary_is_withheld_once_its_authors_focus_has_become_sensitive() {
    let tags = SensitiveTags::in_memory();
    let stamped = frame("ordinary-pane", Some(("late-author", false)));
    for trust in NETWORK {
        assert!(
            may_receive(trust, &stamped, &tags),
            "{trust:?}: control, not yet sensitive"
        );
    }
    tags.mark_tag("late-author");
    for trust in NETWORK {
        assert!(!may_receive(trust, &stamped, &tags), "{trust:?}");
    }
    for trust in LOCAL {
        assert!(may_receive(trust, &stamped, &tags), "{trust:?}");
    }
}

#[test]
fn a_frame_in_a_sensitive_focus_is_withheld_whoever_wrote_it() {
    let tags = SensitiveTags::in_memory();
    tags.mark_tag("secret-pane");
    for author in [None, Some(("anyone", false))] {
        let f = frame("secret-pane", author);
        for trust in NETWORK {
            assert!(!may_receive(trust, &f, &tags), "{trust:?} {author:?}");
        }
        for trust in LOCAL {
            assert!(may_receive(trust, &f, &tags), "{trust:?} {author:?}");
        }
    }
}
