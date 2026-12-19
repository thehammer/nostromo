//! What an agent put in a pane is shown to a client that connects later and
//! after a daemon restart, to the right audience only (A2UI adoption, slice 1:
//! "State and replay", and rule T7: the audience is the stricter of the pane's
//! focus and the author's), over real sockets.
//!
//! The daemon's own front end (`tests/support/ws_rig.rs`: a Unix socket, the
//! unauthenticated TCP listener and the WebSocket listener of paired devices)
//! says who receives what; an agent's `nostromo.set_pane_content` is a real
//! tool call over an MCP state wired to the same broadcast channel, session
//! manager and pane content provider. The pane registry is store-backed, and a
//! "daemon restart" is a new rig over the same store directory.
//!
//! * A paired device, an operator app, any other local process and a TCP peer
//!   that connect after an ordinary agent pushed a snapshot are replayed it with
//!   no further agent action; after a restart too, with the same author stamp
//!   and interface version.
//! * A snapshot a sensitive-focus agent wrote into an ordinary focus's pane
//!   reaches the operator's app and local processes only: live, on a later
//!   attach, on the startup repaint and after a restart (the stamp is stored,
//!   it does not depend on the focus still being sensitive).
//! * A snapshot an ordinary agent wrote into a sensitive focus's pane is stored,
//!   shown to the operator's app, and never replayed to a network peer.
//! * After a reset or the pane's removal nobody is replayed it.
//! * The startup repaint broadcasts each kept snapshot with its stored author.
//!
//! "Nothing arrived" is proven with a barrier, a frame with no topic broadcast
//! after the event on the same ordered path: once a connection has read it,
//! anything it was going to be sent earlier has been. A connecting client's sync
//! is the same barrier for its attach replay. No sleeps.

#[path = "support/ws_rig.rs"]
mod rig;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{PaneTree, ServerMsg, Topic};
use nostromo::mcp::pane_sources::{repaint_stored_agent_content, McpPaneContentProvider};
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, PerriDaemonState};
use rig::{Conn, Rig};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast;

/// Text inside a snapshot an agent pushed. Where it must not go, it must not appear.
const MARKER: &str = "REPLAY-MARKER-5521";

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

fn snapshot(label: &str) -> Value {
    json!({ "label": label, "marker": MARKER, "rows": [1, 2, 3], "ok": true })
}

// ── the daemon under test ─────────────────────────────────────────────────────

struct Net {
    rig: Rig,
    state: McpSharedState,
    tags: SensitiveTags,
    panes: Arc<Mutex<PaneRegistry>>,
}

/// The store a daemon keeps its panes in; a second `net` over it is the daemon
/// after a restart.
fn store_path(dir: &Path) -> PathBuf {
    dir.join("daemon-panes.json")
}

/// A daemon over the pane store in `dir`.
async fn net(allow_cross_focus: bool, dir: &Path) -> Net {
    isolate_home();
    let rig = Rig::new().await;
    let panes = Arc::new(Mutex::new(PaneRegistry::with_store_path(store_path(dir))));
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
        pane_policy: PaneWritePolicy {
            allow_cross_focus,
            ..Default::default()
        },
        visuals: Default::default(),
    };
    let state = McpSharedState::for_daemon(backend);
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

    fn mark_sensitive(&self, tag: &str) {
        self.tags.mark_tag(tag);
    }

    /// `caller` pushes `value` as a json_snapshot into `target`'s `notes` pane.
    async fn push(&self, caller: &str, target: &str, value: Value) {
        let args = json!({
            "view_id": target, "pane_id": "notes",
            "content": { "type": "json_snapshot", "value": value },
        });
        match dispatch(
            "nostromo.set_pane_content",
            Some(&args),
            &self.state,
            Some(caller),
        )
        .await
        {
            ToolResult::Ok(content) => {
                let out: Value =
                    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(out["ok"], true, "{out}");
            }
            _ => panic!("set_pane_content was refused by the dispatcher"),
        }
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
    /// A paired device (an iPhone) on the WebSocket listener.
    device: Conn,
}

/// Connect one of each, subscribed to the layout topic; each has been replayed
/// what the daemon replays on attach by the time this returns.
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

    fn everyone(&self) -> [(&'static str, &Conn); 4] {
        [
            ("app", &self.app),
            ("local", &self.local),
            ("tcp", &self.tcp),
            ("device", &self.device),
        ]
    }
}

fn unique() -> usize {
    static N: AtomicUsize = AtomicUsize::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

fn pane_content_for(conn: &Conn, tag: &str) -> Vec<Value> {
    conn.raw
        .iter()
        .map(|r| serde_json::from_str::<Value>(r).unwrap())
        .filter(|v| v["type"] == "pane_content" && v["tag"] == tag)
        .collect()
}

fn saw(conn: &Conn, needle: &str) -> bool {
    conn.raw.iter().any(|r| r.contains(needle))
}

/// The pane content a peer was sent for `tag`: exactly one frame, its parts
/// that identify what was kept (content and author).
fn the_frame(kind: &str, conn: &Conn, tag: &str) -> Value {
    let mut frames = pane_content_for(conn, tag);
    assert_eq!(frames.len(), 1, "{kind}: {frames:?}");
    let frame = frames.remove(0);
    assert_eq!(frame["pane_id"], "notes", "{kind}");
    assert_eq!(frame["content"]["kind"], "json_snapshot", "{kind}");
    frame
}

/// The pane content frame `tag`'s `notes` pane was broadcast as, live, with
/// a subscription made before the push.
async fn live_frame(rx: &mut broadcast::Receiver<ServerMsg>, tag: &str) -> Value {
    loop {
        let msg = rx.recv().await.expect("the broadcast channel");
        if matches!(msg, ServerMsg::PaneContent { .. }) {
            let v = serde_json::to_value(&msg).unwrap();
            if v["tag"] == tag {
                return v;
            }
        }
    }
}

/// Is `replayed` what the agent's push put on the wire (content and author)?
fn same_pane_content(kind: &str, replayed: &Value, live: &Value) {
    assert_eq!(replayed["content"], live["content"], "{kind}: content");
    assert_eq!(replayed["author"], live["author"], "{kind}: author");
}

/// No peer was sent pane content for `tag`, nor anything carrying `needle`.
fn assert_none_replayed(p: &Peers, tag: &str, needle: &str, what: &str) {
    for (kind, conn) in p.everyone() {
        assert!(
            pane_content_for(conn, tag).is_empty(),
            "{kind}: {what}: {:?}",
            conn.raw
        );
        assert!(!saw(conn, needle), "{kind}: {what}");
    }
}

// ── a client that connects later ──────────────────────────────────────────────

#[tokio::test]
async fn a_device_and_an_app_that_connect_after_an_agent_pushed_a_snapshot_are_replayed_it() {
    let store = TempDir::new().unwrap();
    let net = net(false, store.path()).await;
    net.seed("cody-1");
    let mut live = net.rig.server.tx.subscribe();
    net.push("cody-1", "cody-1", snapshot("first")).await;
    let pushed = live_frame(&mut live, "cody-1").await;
    assert!(
        pushed["content"]["interface"].is_object(),
        "set-up: {pushed}"
    );

    // Nobody was connected: what these read is the attach replay alone.
    let p = peers(&net).await;

    for (kind, conn) in p.everyone() {
        let frame = the_frame(kind, conn, "cody-1");
        same_pane_content(kind, &frame, &pushed);
        assert_eq!(
            frame["author"],
            json!({ "tag": "cody-1", "local_only": false }),
            "{kind}"
        );
        assert_eq!(frame["content"]["value"], snapshot("first"), "{kind}");
        assert!(
            frame["content"]["interface"]["messages"].is_array(),
            "{kind}: the replay carries the interface too"
        );
    }
}

#[tokio::test]
async fn a_client_that_connects_after_a_later_push_is_replayed_only_the_latest_snapshot() {
    let store = TempDir::new().unwrap();
    let net = net(false, store.path()).await;
    net.seed("cody-1");
    let mut live = net.rig.server.tx.subscribe();
    net.push("cody-1", "cody-1", snapshot("first")).await;
    live_frame(&mut live, "cody-1").await;
    net.push("cody-1", "cody-1", snapshot("second")).await;
    let latest = live_frame(&mut live, "cody-1").await;

    let p = peers(&net).await;

    for (kind, conn) in p.everyone() {
        let frame = the_frame(kind, conn, "cody-1");
        same_pane_content(kind, &frame, &latest);
        assert_eq!(frame["content"]["value"]["label"], "second", "{kind}");
    }
}

#[tokio::test]
async fn after_a_daemon_restart_a_device_and_an_app_are_replayed_the_same_snapshot_with_the_same_author_and_version(
) {
    let store = TempDir::new().unwrap();
    let pushed = {
        let before = net(false, store.path()).await;
        before.seed("cody-1");
        let mut live = before.rig.server.tx.subscribe();
        before.push("cody-1", "cody-1", snapshot("first")).await;
        live_frame(&mut live, "cody-1").await
    };

    let after = net(false, store.path()).await;
    let p = peers(&after).await;

    for (kind, conn) in p.everyone() {
        let frame = the_frame(kind, conn, "cody-1");
        same_pane_content(kind, &frame, &pushed);
        assert_eq!(
            frame["content"]["interface"]["version"], pushed["content"]["interface"]["version"],
            "{kind}: the same interface version"
        );
    }
}

#[tokio::test]
async fn an_unchanged_push_after_a_restart_is_the_same_interface_version_a_client_already_has() {
    let store = TempDir::new().unwrap();
    let pushed = {
        let before = net(false, store.path()).await;
        before.seed("cody-1");
        let mut live = before.rig.server.tx.subscribe();
        before.push("cody-1", "cody-1", snapshot("first")).await;
        live_frame(&mut live, "cody-1").await
    };

    let after = net(false, store.path()).await;
    let mut live = after.rig.server.tx.subscribe();
    after.push("cody-1", "cody-1", snapshot("first")).await;
    let again = live_frame(&mut live, "cody-1").await;

    assert_eq!(
        again["content"]["interface"]["version"], pushed["content"]["interface"]["version"],
        "an app that kept the interface can tell nothing changed"
    );
}

// ── the audience: a sensitive-focus author in an ordinary focus's pane ───────

/// Two ordinary focuses; a sensitive-focus agent writes into `aud-ordinary`
/// (QA cross-focus write) and an ordinary agent into `aud-ordinary-2` (the
/// control, which every peer may have).
async fn write_both(net: &Net) {
    net.seed("aud-ordinary");
    net.seed("aud-ordinary-2");
    net.mark_sensitive("aud-sensitive");
    net.push("aud-sensitive", "aud-ordinary", snapshot("secret author"))
        .await;
    net.push("aud-plain", "aud-ordinary-2", snapshot("ordinary author"))
        .await;
}

fn assert_secret_author_audience(p: &Peers) {
    for (kind, conn) in p.local_ones() {
        let frame = the_frame(kind, conn, "aud-ordinary");
        assert_eq!(
            frame["author"],
            json!({ "tag": "aud-sensitive", "local_only": true }),
            "{kind}"
        );
        assert_eq!(
            frame["content"]["value"]["label"], "secret author",
            "{kind}"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: a sensitive author's snapshot reached a network peer: {:?}",
            conn.raw
        );
        let control = the_frame(kind, conn, "aud-ordinary-2");
        assert_eq!(
            control["content"]["value"]["label"], "ordinary author",
            "{kind}: control: an ordinary author's snapshot is replayed to the network"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(!saw(conn, "secret author"), "{kind}");
    }
}

#[tokio::test]
async fn a_sensitive_agents_snapshot_in_an_ordinary_focus_reaches_the_app_live_and_never_a_device_or_tcp_peer(
) {
    let store = TempDir::new().unwrap();
    let net = net(true, store.path()).await;
    net.seed("aud-ordinary");
    net.seed("aud-ordinary-2");
    net.mark_sensitive("aud-sensitive");
    let mut p = peers(&net).await;

    net.push("aud-sensitive", "aud-ordinary", snapshot("secret author"))
        .await;
    net.push("aud-plain", "aud-ordinary-2", snapshot("ordinary author"))
        .await;
    p.settle(&net).await;

    for (kind, conn) in p.local_ones() {
        let frames = pane_content_for(conn, "aud-ordinary");
        assert_eq!(frames.len(), 1, "{kind}: {frames:?}");
        assert_eq!(
            frames[0]["author"],
            json!({ "tag": "aud-sensitive", "local_only": true }),
            "{kind}"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: {:?}",
            conn.raw
        );
        assert!(!saw(conn, "secret author"), "{kind}");
        assert_eq!(
            pane_content_for(conn, "aud-ordinary-2").len(),
            1,
            "{kind}: control: the ordinary author's snapshot is delivered live"
        );
    }
}

#[tokio::test]
async fn a_sensitive_agents_snapshot_in_an_ordinary_focus_is_replayed_to_the_app_and_never_to_a_device_or_tcp_peer_that_connects_later(
) {
    let store = TempDir::new().unwrap();
    let net = net(true, store.path()).await;
    write_both(&net).await;

    let p = peers(&net).await;

    assert_secret_author_audience(&p);
}

#[tokio::test]
async fn after_a_restart_a_sensitive_agents_snapshot_is_replayed_to_the_app_and_never_to_a_device_or_tcp_peer(
) {
    let store = TempDir::new().unwrap();
    {
        let before = net(true, store.path()).await;
        write_both(&before).await;
    }

    // The daemon comes back; nothing marks `aud-sensitive` sensitive any more,
    // so only the stamp stored with the snapshot withholds it.
    let after = net(false, store.path()).await;
    assert!(!after.tags.tag_is_sensitive("aud-sensitive"), "set-up");
    let p = peers(&after).await;

    assert_secret_author_audience(&p);
}

#[tokio::test]
async fn the_startup_repaint_of_a_sensitive_agents_snapshot_reaches_the_app_and_never_a_device_or_tcp_peer(
) {
    let store = TempDir::new().unwrap();
    {
        let before = net(true, store.path()).await;
        write_both(&before).await;
    }
    let after = net(false, store.path()).await;
    let mut p = peers(&after).await;
    // A client attached before the daemon finished starting is repainted: forget
    // what each was replayed, so what is read below is the repaint alone.
    for conn in [&mut p.app, &mut p.local, &mut p.tcp, &mut p.device] {
        conn.take_all();
        conn.raw.clear();
    }

    repaint_stored_agent_content(&after.state);
    p.settle(&after).await;

    for (kind, conn) in p.local_ones() {
        let frames = pane_content_for(conn, "aud-ordinary");
        assert_eq!(frames.len(), 1, "{kind}: {frames:?}");
        assert_eq!(
            frames[0]["author"],
            json!({ "tag": "aud-sensitive", "local_only": true }),
            "{kind}: the repaint names its stored author"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-ordinary").is_empty(),
            "{kind}: {:?}",
            conn.raw
        );
        assert_eq!(
            pane_content_for(conn, "aud-ordinary-2").len(),
            1,
            "{kind}: control: the ordinary author's snapshot is repainted for the network"
        );
    }
}

// ── the audience: an ordinary agent in a sensitive focus's pane ──────────────

async fn write_into_a_sensitive_focus(net: &Net) {
    net.seed("aud-secret-focus");
    net.mark_sensitive("aud-secret-focus");
    net.seed("aud-ordinary");
    net.push(
        "aud-plain",
        "aud-secret-focus",
        snapshot("in a sensitive focus"),
    )
    .await;
    net.push(
        "aud-plain",
        "aud-ordinary",
        snapshot("in an ordinary focus"),
    )
    .await;
}

fn assert_sensitive_focus_audience(p: &Peers) {
    for (kind, conn) in p.local_ones() {
        let frame = the_frame(kind, conn, "aud-secret-focus");
        assert_eq!(
            frame["content"]["value"]["label"], "in a sensitive focus",
            "{kind}: the operator's app is replayed it"
        );
    }
    for (kind, conn) in p.network_ones() {
        assert!(
            pane_content_for(conn, "aud-secret-focus").is_empty(),
            "{kind}: a sensitive focus's pane content reached a network peer: {:?}",
            conn.raw
        );
        assert!(!saw(conn, "in a sensitive focus"), "{kind}");
        assert_eq!(
            the_frame(kind, conn, "aud-ordinary")["content"]["value"]["label"],
            "in an ordinary focus",
            "{kind}: control: the ordinary focus's snapshot is replayed"
        );
    }
}

#[tokio::test]
async fn an_ordinary_agents_snapshot_in_a_sensitive_focus_is_kept_and_replayed_to_the_app_and_never_to_a_network_peer(
) {
    let store = TempDir::new().unwrap();
    let net = net(true, store.path()).await;
    write_into_a_sensitive_focus(&net).await;
    assert!(
        net.panes
            .lock()
            .unwrap()
            .agent_content_for("aud-secret-focus", "notes")
            .is_some(),
        "the pane is kept: the operator's app is shown it"
    );

    let p = peers(&net).await;

    assert_sensitive_focus_audience(&p);
}

#[tokio::test]
async fn after_a_restart_an_ordinary_agents_snapshot_in_a_sensitive_focus_still_stays_off_the_network(
) {
    let store = TempDir::new().unwrap();
    {
        let before = net(true, store.path()).await;
        write_into_a_sensitive_focus(&before).await;
    }

    let after = net(false, store.path()).await;
    // The focus is sensitive on the restarted daemon too.
    after.mark_sensitive("aud-secret-focus");
    let p = peers(&after).await;

    assert_sensitive_focus_audience(&p);
}

// ── gone is gone ──────────────────────────────────────────────────────────────

/// What the snapshot that is taken away says; it must not be read again.
const GONE: &str = "gone-label-0042";

/// How the snapshot in `cody-gone`'s `notes` pane goes away.
#[derive(Clone, Copy, Debug)]
enum Removal {
    Reset,
    PaneClosed,
    FocusRemoved,
    OtherContent,
}

impl Removal {
    async fn apply(self, net: &Net) {
        match self {
            Removal::Reset => {
                net.panes.lock().unwrap().reset("cody-gone").unwrap();
            }
            Removal::PaneClosed => {
                // The pane goes from the layout; the focus stays.
                net.panes
                    .lock()
                    .unwrap()
                    .set_layout("cody-gone", &json!({ "tree": PaneTree::leaf("repl") }))
                    .unwrap();
            }
            Removal::FocusRemoved => {
                assert!(net.panes.lock().unwrap().remove_focus("cody-gone"));
            }
            Removal::OtherContent => {
                let args = json!({
                    "view_id": "cody-gone", "pane_id": "notes",
                    "content": { "type": "text", "text": "plain text now" },
                });
                let out = dispatch(
                    "nostromo.set_pane_content",
                    Some(&args),
                    &net.state,
                    Some("cody-gone"),
                )
                .await;
                assert!(matches!(out, ToolResult::Ok(_)));
            }
        }
    }
}

/// Two focuses with a snapshot each; `removal` takes the first one's away.
/// Afterwards no peer is replayed it, a restart does not bring it back, and the
/// other is still replayed (so a replay is working at all).
async fn assert_nobody_is_replayed_the_removed_snapshot(removal: Removal) {
    let store = TempDir::new().unwrap();
    {
        let before = net(false, store.path()).await;
        before.seed("cody-gone");
        before.seed("cody-stays");
        before.push("cody-gone", "cody-gone", snapshot(GONE)).await;
        before
            .push("cody-stays", "cody-stays", snapshot("stays"))
            .await;

        removal.apply(&before).await;

        let p = peers(&before).await;
        assert_none_replayed(
            &p,
            "cody-gone",
            GONE,
            &format!("{removal:?}: replayed after the removal"),
        );
        for (kind, conn) in p.everyone() {
            let frame = the_frame(kind, conn, "cody-stays");
            assert_eq!(frame["content"]["value"]["label"], "stays", "{kind}");
        }
    }

    let after = net(false, store.path()).await;
    let p = peers(&after).await;
    assert_none_replayed(
        &p,
        "cody-gone",
        GONE,
        &format!("{removal:?}: replayed after a restart"),
    );
    for (kind, conn) in p.everyone() {
        assert_eq!(
            pane_content_for(conn, "cody-stays").len(),
            1,
            "{kind}: control after the restart"
        );
    }
}

#[tokio::test]
async fn after_a_reset_nobody_is_replayed_the_snapshot_not_even_after_a_restart() {
    assert_nobody_is_replayed_the_removed_snapshot(Removal::Reset).await;
}

#[tokio::test]
async fn after_the_pane_is_removed_nobody_is_replayed_the_snapshot_not_even_after_a_restart() {
    assert_nobody_is_replayed_the_removed_snapshot(Removal::PaneClosed).await;
}

#[tokio::test]
async fn after_the_focus_is_removed_nobody_is_replayed_the_snapshot_not_even_after_a_restart() {
    assert_nobody_is_replayed_the_removed_snapshot(Removal::FocusRemoved).await;
}

#[tokio::test]
async fn after_other_content_replaces_the_snapshot_nobody_is_replayed_it_not_even_after_a_restart()
{
    assert_nobody_is_replayed_the_removed_snapshot(Removal::OtherContent).await;
}

// ── the startup repaint ───────────────────────────────────────────────────────

/// Read from `rx` through a barrier published now: every pane content frame
/// the daemon broadcast since the last read.
async fn broadcast_since(net: &Net, rx: &mut broadcast::Receiver<ServerMsg>) -> Vec<Value> {
    let barrier = format!("repaint-barrier-{}", unique());
    net.rig.server.broadcast(ServerMsg::Error {
        message: barrier.clone(),
    });
    let mut frames = Vec::new();
    loop {
        match rx.recv().await.expect("the broadcast channel") {
            ServerMsg::Error { message } if message == barrier => return frames,
            m @ ServerMsg::PaneContent { .. } => frames.push(serde_json::to_value(&m).unwrap()),
            _ => {}
        }
    }
}

#[tokio::test]
async fn the_startup_repaint_broadcasts_each_kept_snapshot_with_its_stored_author() {
    let store = TempDir::new().unwrap();
    let net = net(true, store.path()).await;
    net.seed("cody-1");
    net.seed("aud-ordinary");
    let mut rx = net.rig.server.tx.subscribe();
    net.push("cody-1", "cody-1", snapshot("own")).await;
    let hold = net.tags.hold_sensitive("aud-sensitive");
    net.push("aud-sensitive", "aud-ordinary", snapshot("cross"))
        .await;
    drop(hold);
    assert!(
        !net.tags.tag_is_sensitive("aud-sensitive"),
        "set-up: ordinary again"
    );
    let mut pushed = broadcast_since(&net, &mut rx).await;
    assert_eq!(pushed.len(), 2, "set-up: {pushed:?}");

    repaint_stored_agent_content(&net.state);
    let mut repainted = broadcast_since(&net, &mut rx).await;

    let key = |v: &Value| v["tag"].as_str().unwrap().to_string();
    pushed.sort_by_key(key);
    repainted.sort_by_key(key);
    assert_eq!(repainted.len(), 2, "{repainted:?}");
    for (live, again) in pushed.iter().zip(&repainted) {
        assert_eq!(again["tag"], live["tag"]);
        assert_eq!(again["pane_id"], live["pane_id"]);
        assert_eq!(again["content"], live["content"], "{}", live["tag"]);
        assert_eq!(again["author"], live["author"], "{}", live["tag"]);
    }
    let cross = repainted
        .iter()
        .find(|f| f["tag"] == "aud-ordinary")
        .unwrap();
    assert_eq!(
        cross["author"],
        json!({ "tag": "aud-sensitive", "local_only": true })
    );
    let own = repainted.iter().find(|f| f["tag"] == "cody-1").unwrap();
    assert_eq!(
        own["author"],
        json!({ "tag": "cody-1", "local_only": false })
    );
}

#[tokio::test]
async fn the_startup_repaint_of_a_daemon_with_nothing_kept_broadcasts_nothing() {
    let store = TempDir::new().unwrap();
    let net = net(false, store.path()).await;
    net.seed("cody-1");
    let mut rx = net.rig.server.tx.subscribe();

    repaint_stored_agent_content(&net.state);

    assert!(broadcast_since(&net, &mut rx).await.is_empty());
}
