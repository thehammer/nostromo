//! Q2b: one set of hidden states for all the operator's Macs.
//!
//! The primary keeps the manual states (defer, ignore, hold).  A personal
//! satellite mirrors the full set and forwards its writes up the uplink; a work
//! satellite keeps none.  Everything here runs from outside, through the two
//! public doors: the queue handle each daemon gives its panes
//! (`HiddenStoreHandle::apply`, `history`, `snapshot`) and the frames on the
//! uplink.
//!
//! * a real primary (the ws rig, with a queue source on a fake GitHub) and real
//!   satellites (their own server, `bind_uplink`, and a queue source on the
//!   same fake GitHub), all in one runtime;
//! * a *crafted satellite* that speaks the uplink by hand, for what the primary
//!   writes to a satellite and what it does with one that misbehaves;
//! * a *crafted primary* (a bare WebSocket server) for what a satellite does
//!   with a primary that is slow, gone, or wrong.
//!
//! The two real queue sources read one `wiremock` server, so both Macs see
//! exactly the same GitHub facts.  Nothing here reaches a real host or a real
//! GitHub.  End to end the uplink is real sockets, so those waits are bounded
//! polls on the wall clock; the five-second wait and the 500 ms coalescing are
//! pinned on the paused clock where they are unit-sized
//! (`src/data/perri_curation/handle.rs`, `src/ipc/hidden_sync.rs`, and the
//! coalescing test below).

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err)]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use wiremock::MockServer;

use nostromo::config::{Config, SatelliteSetup, UplinkConfig};
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_curation::clock::{FixedClock, QueueClock};
use nostromo::data::perri_curation::handle::{
    Command, HandleReceiver, HiddenStoreHandle, ManualStates, PrimaryLink, QueueOp, QueueOpError,
    ReplicaAnswer, ReplicaLink, ReplicaRequest, REPLICA_TIMEOUT,
};
use nostromo::data::perri_curation::import::{self, ImportOutcome};
use nostromo::data::perri_curation::revision::RevisionTracker;
use nostromo::data::perri_curation::store::{HiddenEntry, HOLDS_FILE, IMPORT_MARKER_FILE};
use nostromo::data::perri_curation::{
    ManualState, MirrorState, QueueCounts, QueueCuration, QueueGroup, SetBy, SetByKind, StoreMode,
};
use nostromo::data::perri_queue::{HiddenFacts, PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    apply_queue_op, render_with_suppression, PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE,
};
use nostromo::data::perri_suppress::SuppressStore;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer::{redact_for_uplink_metadata, SensitiveTags};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::perri_state::build_perri_state;
use nostromo::ipc::protocol::{ClientMsg, PerriQueueVerb, ServerMsg, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::uplink::UplinkTimings;
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::SessionManager;

#[path = "support/queue_world.rs"]
mod world;
use world::{mount_user, World, ME, REPO};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

/// The clock every queue source here runs on, after every `updated_at` in the
/// fixture.
const START: &str = "2026-12-15T10:00:00Z";

/// Numbers of the fixture's PRs.
const A: u64 = 101;
const B: u64 = 102;
const W1: u64 = 111;
const H1: u64 = 121;
const H2: u64 = 122;

const SAT: &str = "example-satellite";
const WORK: &str = "example-work";

fn ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

// ── the ops, as a pane or Perri would send them ──────────────────────────────

fn defer(n: u64, reason: &str, to: Option<&str>) -> QueueOp {
    QueueOp::Defer {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        deferred_to: to.map(Into::into),
        until: None,
        resurface_on_new_head: None,
    }
}

fn ignore(n: u64, reason: &str) -> QueueOp {
    QueueOp::Ignore {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        until: None,
        until_head_changes: None,
    }
}

fn hold(n: u64, reason: &str) -> QueueOp {
    QueueOp::Hold {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        until: None,
    }
}

fn unhide(n: u64) -> QueueOp {
    QueueOp::Unhide {
        repo: REPO.into(),
        number: n,
    }
}

// ── waiting ──────────────────────────────────────────────────────────────────

/// Poll `cond` every 20 ms until it holds; fail after `within`.
async fn eventually(what: &str, within: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const PATIENT: Duration = Duration::from_secs(10);

/// `fut`, or a failed test if it is still not done after `PATIENT`.  A write
/// that waits on a loop which is not there would otherwise wait forever.
async fn within<F: std::future::Future>(fut: F) -> F::Output {
    tokio::time::timeout(PATIENT, fut)
        .await
        .unwrap_or_else(|_| panic!("still waiting after {PATIENT:?}"))
}

// ── the fake GitHub, one for every Mac ───────────────────────────────────────

#[allow(dead_code)] // held so the daemon lives as long as the test
struct Fake {
    server: MockServer,
    world: World,
}

impl Fake {
    async fn new() -> Fake {
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let world = World::load();
        world.mount(&server).await;
        mount_user(&server).await;
        Fake { server, world }
    }
}

// ── one Mac's queue source ───────────────────────────────────────────────────

/// A queue source running its own loop, and the doors to it.
struct Queue {
    handle: HiddenStoreHandle,
    snap: watch::Receiver<Option<PrQueueSnapshot>>,
    refresh: mpsc::UnboundedSender<()>,
    /// Kept so the source's relay channel stays open for the test's length.
    _relay: mpsc::UnboundedSender<nostromo::data::relay_client::QueueSignal>,
    dir: TempDir,
}

impl Queue {
    /// Start a source in `mode` for a Mac that calls itself `label`.  `ignore`
    /// is the text of Perri's old ignore file, if the Mac has one.
    fn start(world: &World, mode: StoreMode, label: &str, ignore: Option<&str>) -> Queue {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts,
            "github.com:\n  oauth_token: test-token\n  user: operator\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");
        let perri = dir.path().join("perri");
        std::fs::create_dir_all(perri.join("pr-cache")).unwrap();
        // A fresh per-PR cache for every PR, so the source's detail prefetch
        // (which uses a client that cannot be pointed at a fake server) has
        // nothing to fetch.
        for p in &world.prs {
            let n = p["number"].as_u64().unwrap();
            std::fs::write(
                perri
                    .join("pr-cache")
                    .join(format!("{}-{n}.json", REPO.replace('/', "-"))),
                json!({ "head_sha": p["head"] }).to_string(),
            )
            .unwrap();
        }
        if let Some(text) = ignore {
            std::fs::write(perri.join("ignore.jsonl"), text).unwrap();
        }
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let config = Config {
            github_token_path: Some(hosts),
            perri_state: Some(perri),
            jira_credentials_path: Some(dir.path().join("no-jira.json")),
            ..Default::default()
        };
        let clock: Arc<dyn QueueClock> = Arc::new(FixedClock::new(ts(START), Tz::UTC));
        let manual = ManualStates::for_mode(mode, &state, clock);
        let (handle, commands) = HiddenStoreHandle::channel_for(label, mode);
        let (snap, refresh, relay) =
            PerriQueueNativeSource::spawn(config, Some(state), manual, commands);
        Queue {
            handle,
            snap,
            refresh,
            _relay: relay,
            dir,
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn ignore_file(&self) -> PathBuf {
        self.dir.path().join("perri").join("ignore.jsonl")
    }

    fn snapshot(&self) -> PrQueueSnapshot {
        self.snap.borrow().clone().unwrap_or_default()
    }

    /// The first full fetch has landed.
    fn fetched(&self) -> bool {
        self.snap
            .borrow()
            .as_ref()
            .is_some_and(|s| s.generated_at.is_some() && !s.stale && s.error.is_none())
    }

    async fn wait_fetched(&self) {
        eventually("the first fetch", PATIENT, || self.fetched()).await;
    }

    /// The facts of row `number`, visible or hidden.
    fn row(&self, number: u64) -> Option<PrQueueItem> {
        let s = self.snapshot();
        s.items
            .iter()
            .chain(&s.hidden)
            .find(|i| i.number == number)
            .cloned()
    }

    fn hidden(&self, number: u64) -> Option<HiddenFacts> {
        self.row(number).and_then(|r| r.hidden)
    }

    fn group(&self, number: u64) -> Option<QueueGroup> {
        self.row(number).and_then(|r| r.group)
    }

    fn curation(&self) -> QueueCuration {
        self.snapshot().curation.expect("a curated snapshot")
    }

    /// Every PR's group.
    fn groups(&self) -> BTreeMap<u64, Option<QueueGroup>> {
        let s = self.snapshot();
        s.items
            .iter()
            .chain(&s.hidden)
            .map(|i| (i.number, i.group))
            .collect()
    }

    /// The `PerriState` frame this Mac would send its panes now.
    fn perri_state(&self) -> (Vec<PrQueueItem>, Vec<PrQueueItem>, Option<QueueCuration>) {
        let snap = self.snapshot();
        match build_perri_state("perri", Some(&snap), None, None) {
            ServerMsg::PerriState {
                queue,
                queue_hidden,
                curation,
                ..
            } => (queue, queue_hidden, curation),
            other => panic!("not a perri_state: {other:?}"),
        }
    }

    /// A state in the mirror, as the primary's entry for `number`.
    fn mirrored(&self, number: u64) -> Option<HiddenEntry> {
        self.handle
            .snapshot()
            .iter()
            .find(|e| e.number == number)
            .cloned()
    }

    fn holds_file(&self) -> PathBuf {
        self.state_dir().join(HOLDS_FILE)
    }

    fn marker_file(&self) -> PathBuf {
        self.state_dir().join(IMPORT_MARKER_FILE)
    }
}

// ── a satellite daemon ───────────────────────────────────────────────────────

#[allow(dead_code)] // held so the daemon lives as long as the test
struct SatNode {
    server: Server,
    session_mgr: Arc<Mutex<SessionManager>>,
    _tmp: TempDir,
}

fn setup_for(name: &str, url: String, token_path: PathBuf, egress: Egress) -> SatelliteSetup {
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
            share_transcripts: true,
            pin: None,
        },
        phi_repos: vec!["admin-portal".into(), "referral-monitor".into()],
    }
}

/// A satellite daemon dialing `url`.  Its queue handle (if any) is in place
/// *before* the uplink starts, as it is in `nostromd`.
fn start_satellite(
    url: String,
    token: &str,
    name: &str,
    egress: Egress,
    queue: Option<HiddenStoreHandle>,
) -> SatNode {
    start_satellite_with(url, token, name, egress, queue, UplinkTimings::default())
}

/// [`start_satellite`] with the uplink's timings set (the grace period a
/// replica keeps its copy of the set for, for one).
fn start_satellite_with(
    url: String,
    token: &str,
    name: &str,
    egress: Egress,
    queue: Option<HiddenStoreHandle>,
    timings: UplinkTimings,
) -> SatNode {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("ids.json"),
    )));
    if let Some(handle) = queue {
        session_mgr
            .lock()
            .unwrap()
            .configure_perri_queue_handle(handle);
    }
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
    server.bind_uplink_with_timings(
        setup_for(name, url, token_path, egress),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        decisions,
        timings,
    );
    SatNode {
        server,
        session_mgr,
        _tmp: tmp,
    }
}

fn dead_url() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    format!("ws://127.0.0.1:{port}")
}

// ── the primary ──────────────────────────────────────────────────────────────

/// A real primary: the ws rig, with the queue source in `Home` mode on its
/// session manager, as `nostromd` configures it.
struct Primary {
    rig: Rig,
    queue: Queue,
}

impl Primary {
    async fn start(fake: &Fake) -> Primary {
        let rig = Rig::new().await;
        let queue = Queue::start(&fake.world, StoreMode::Home, "example-primary", None);
        rig.session_mgr
            .lock()
            .unwrap()
            .configure_perri_queue_handle(queue.handle.clone());
        queue.wait_fetched().await;
        Primary { rig, queue }
    }

    /// The pane's verb on the primary.
    async fn pane(&self, op: QueueOp) -> Result<(), QueueOpError> {
        self.queue
            .handle
            .apply(op, SetBy::operator(self.queue.handle.operator_label()))
            .await
            .map(|_| ())
    }

    fn enrol(&self, name: &str, egress: Egress) -> Minted {
        let r = self
            .rig
            .registry
            .redeem_with_egress(
                name,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(egress),
                None,
            )
            .expect("a satellite record");
        Minted {
            device_id: r.device_id,
            token: r.token,
            name: r.name,
        }
    }

    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.rig.ws_port)
    }

    /// The entry the primary keeps for `number`.
    fn entry(&self, number: u64) -> Option<HiddenEntry> {
        self.queue.mirrored(number)
    }

    fn entries(&self) -> usize {
        self.queue.handle.snapshot().len()
    }
}

/// A personal satellite daemon with a queue source in `Replica` mode.
#[allow(dead_code)] // held so the daemon lives as long as the test
struct Replica {
    node: SatNode,
    queue: Queue,
}

impl Replica {
    async fn join(p: &Primary, fake: &Fake, name: &str, ignore: Option<&str>) -> Replica {
        Replica::join_with(p, fake, name, ignore, p.url(), UplinkTimings::default()).await
    }

    /// A personal satellite dialing `url` (the primary's, or a [`Cut`] in
    /// front of it) with its own uplink timings.
    async fn join_with(
        p: &Primary,
        fake: &Fake,
        name: &str,
        ignore: Option<&str>,
        url: String,
        timings: UplinkTimings,
    ) -> Replica {
        let m = p.enrol(name, Egress::Personal);
        let queue = Queue::start(&fake.world, StoreMode::Replica, "Example Satellite", ignore);
        let node = start_satellite_with(
            url,
            &m.token,
            name,
            Egress::Personal,
            Some(queue.handle.clone()),
            timings,
        );
        Rig::wait_until("the uplink to be admitted", || {
            p.rig.hub.router().is_connected(name)
        })
        .await;
        queue.wait_fetched().await;
        Replica { node, queue }
    }
}

/// A TCP relay between a satellite and the primary that a test can cut: every
/// open connection is closed and new ones are refused until it is let through
/// again.  The satellite's uplink sees exactly what a lost network looks like,
/// and the test decides how long it lasts.
struct Cut {
    port: u16,
    state: Arc<Mutex<CutState>>,
    changed: Arc<tokio::sync::Notify>,
}

struct CutState {
    /// New connections are carried through.
    open: bool,
    /// Moves when open connections are to be closed.
    generation: u64,
    /// Connections carried through, ever.
    carried: usize,
}

impl Cut {
    async fn in_front_of(primary_port: u16) -> Cut {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(CutState {
            open: true,
            generation: 0,
            carried: 0,
        }));
        let changed = Arc::new(tokio::sync::Notify::new());
        let (st, ch) = (Arc::clone(&state), Arc::clone(&changed));
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                let born = {
                    let mut s = st.lock().unwrap();
                    if !s.open {
                        continue; // dropped: refused
                    }
                    s.carried += 1;
                    s.generation
                };
                let (st, ch) = (Arc::clone(&st), Arc::clone(&ch));
                tokio::spawn(async move {
                    let Ok(mut up) = TcpStream::connect(("127.0.0.1", primary_port)).await else {
                        return;
                    };
                    let relay = tokio::io::copy_bidirectional(&mut client, &mut up);
                    let cut = async {
                        loop {
                            // Register for the wake-up before looking.
                            let notified = ch.notified();
                            if st.lock().unwrap().generation != born {
                                return;
                            }
                            notified.await;
                        }
                    };
                    tokio::select! {
                        _ = relay => {}
                        _ = cut => {}
                    }
                });
            }
        });
        Cut {
            port,
            state,
            changed,
        }
    }

    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    /// Close every connection and refuse new ones.
    fn cut(&self) {
        {
            let mut s = self.state.lock().unwrap();
            s.open = false;
            s.generation += 1;
        }
        self.changed.notify_waiters();
    }

    /// Close every open connection; a new one is carried through.
    fn hang_up_all(&self) {
        self.state.lock().unwrap().generation += 1;
        self.changed.notify_waiters();
    }

    /// Let connections through again.
    fn restore(&self) {
        self.state.lock().unwrap().open = true;
    }

    /// How many connections have been carried through so far.
    fn carried(&self) -> usize {
        self.state.lock().unwrap().carried
    }
}

/// A work satellite daemon with a queue source in `Off` mode.
struct WorkNode {
    _node: SatNode,
    queue: Queue,
}

impl WorkNode {
    async fn join(p: &Primary, fake: &Fake, name: &str, ignore: Option<&str>) -> WorkNode {
        let m = p.enrol(name, Egress::Work);
        let queue = Queue::start(&fake.world, StoreMode::Off, "kobe", ignore);
        let node = start_satellite(
            p.url(),
            &m.token,
            name,
            Egress::Work,
            Some(queue.handle.clone()),
        );
        Rig::wait_until("the uplink to be admitted", || {
            p.rig.hub.router().is_connected(name)
        })
        .await;
        queue.wait_fetched().await;
        WorkNode { _node: node, queue }
    }
}

// ── a crafted satellite: the uplink spoken by hand ───────────────────────────

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Crafted {
    ws: WsStream,
    frames: Vec<Value>,
    closed: Option<Option<u16>>,
    minted: Minted,
    egress: Egress,
}

fn kind_of(frame: &Value) -> &str {
    frame.get("uplink").and_then(Value::as_str).unwrap_or("")
}

fn decode_server(frame: &Value) -> ServerMsg {
    serde_json::from_value(frame["msg"].clone())
        .unwrap_or_else(|e| panic!("an undecodable server frame ({e}): {frame}"))
}

impl Crafted {
    /// Dial, `Hello` as the record's own host and egress, `Subscribe`, and wait
    /// for the `DeviceAdminLevel` that says it is in.
    async fn admit(rig: &Rig, minted: &Minted, egress: Egress) -> Crafted {
        let mut req = format!("ws://127.0.0.1:{}/", rig.ws_port)
            .into_client_request()
            .expect("a request");
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", minted.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the WebSocket upgrade completes");
        let mut s = Crafted {
            ws,
            frames: Vec::new(),
            closed: None,
            minted: minted.clone(),
            egress,
        };
        s.client_json(json!({
            "type": "hello",
            "client_id": "crafted-satellite",
            "protocol_version": PROTOCOL_VERSION,
            "role": {"kind": "satellite", "host": minted.name, "egress": egress.as_str()},
        }))
        .await;
        s.next_server("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await;
        s.client(&Conn::subscribe(vec![])).await;
        s.next_server("DeviceAdminLevel", |m| {
            matches!(m, ServerMsg::DeviceAdminLevel { .. })
        })
        .await;
        s
    }

    async fn reconnect(&self, rig: &Rig) -> Crafted {
        Crafted::admit(rig, &self.minted, self.egress).await
    }

    async fn send_value(&mut self, v: Value) {
        assert!(self.ws.send(Message::Text(v.to_string())).await.is_ok());
    }

    async fn client_json(&mut self, msg: Value) {
        self.send_value(json!({"uplink": "client", "msg": msg}))
            .await;
    }

    async fn client(&mut self, msg: &ClientMsg) {
        self.send_value(json!({"uplink": "client", "msg": msg}))
            .await;
    }

    async fn publish(&mut self, msg: &ServerMsg) {
        self.send_value(json!({"uplink": "publish", "msg": msg}))
            .await;
    }

    async fn reply(&mut self, id: &str, msg: &ServerMsg) {
        self.send_value(json!({"uplink": "reply", "id": id, "msg": msg}))
            .await;
    }

    async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn pull(&mut self, within: Duration) {
        if self.closed.is_some() {
            return;
        }
        match tokio::time::timeout(within, self.ws.next()).await {
            Err(_) => {}
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: Value = serde_json::from_str(&t)
                    .unwrap_or_else(|e| panic!("a non-JSON frame ({e}): {t}"));
                self.frames.push(v);
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                self.closed = Some(frame.map(|CloseFrame { code, .. }| u16::from(code)));
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_))) | Ok(None) => self.closed = Some(None),
        }
    }

    /// The first unread `server` frame `pred` accepts.
    async fn next_server(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        let end = Instant::now() + READ_TIMEOUT;
        loop {
            let at = self
                .frames
                .iter()
                .position(|f| kind_of(f) == "server" && pred(&decode_server(f)));
            if let Some(i) = at {
                return decode_server(&self.frames.remove(i));
            }
            if let Some(code) = self.closed {
                panic!(
                    "closed ({code:?}) while waiting for {what}; unread: {:#?}",
                    self.frames
                );
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}; unread: {:#?}",
                self.frames
            );
            self.pull(left).await;
        }
    }

    /// The next `PerriHiddenSync`: its revision and entries.
    async fn next_sync(&mut self) -> (u64, Vec<HiddenEntry>) {
        match self
            .next_server("a PerriHiddenSync", |m| {
                matches!(m, ServerMsg::PerriHiddenSync { .. })
            })
            .await
        {
            ServerMsg::PerriHiddenSync {
                store_revision,
                entries,
            } => (store_revision, entries),
            _ => unreachable!(),
        }
    }

    /// Every unread `server` frame, decoded.
    fn server_msgs(&self) -> Vec<ServerMsg> {
        self.frames
            .iter()
            .filter(|f| kind_of(f) == "server")
            .map(decode_server)
            .collect()
    }

    /// Everything the primary has written to this socket so far, as text.
    fn raw(&self) -> String {
        self.frames
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Send the verb `make` builds and wait for the frame that carries its
    /// `request_id`.
    async fn call(&mut self, make: impl FnOnce(String) -> ClientMsg) -> ServerMsg {
        let rid = request_id();
        let msg = make(rid.clone());
        self.client(&msg).await;
        self.next_server("the answer to a request", move |m| {
            serde_json::to_value(m)
                .ok()
                .and_then(|v| v.get("request_id").cloned())
                == Some(json!(rid))
        })
        .await
    }

    /// A round trip that always has an answer (a revoke of a device that does
    /// not exist).  The primary writes this socket in order, so everything it
    /// queued for this satellite before the answer is in `frames` when it
    /// returns.
    async fn barrier(&mut self) {
        self.call(|rid| ClientMsg::DeviceRevoke {
            device: format!("no-such-device-{rid}"),
            request_id: rid,
        })
        .await;
    }

    async fn write(
        &mut self,
        op: PerriQueueVerb,
        number: u64,
        reason: Option<&str>,
        actor: SetBy,
    ) -> ServerMsg {
        self.call(|request_id| ClientMsg::PerriHiddenWrite {
            request_id,
            op,
            repo: REPO.into(),
            number,
            reason: reason.map(Into::into),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
            actor,
        })
        .await
    }

    async fn history(&mut self, number: u64) -> ServerMsg {
        self.call(|request_id| ClientMsg::PerriHiddenHistory {
            request_id,
            repo: REPO.into(),
            number,
        })
        .await
    }
}

/// The outcome word of an answer to a hidden write or history read.
fn outcome_of(msg: &ServerMsg) -> &str {
    match msg {
        ServerMsg::PerriHiddenWriteResult { outcome, .. }
        | ServerMsg::PerriHiddenHistoryResp { outcome, .. } => outcome,
        other => panic!("not an answer to a hidden verb: {other:?}"),
    }
}

fn is_hidden_frame(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::PerriHiddenSync { .. }
            | ServerMsg::PerriHiddenWriteResult { .. }
            | ServerMsg::PerriHiddenHistoryResp { .. }
    )
}

// ── a crafted primary: a bare WebSocket server ───────────────────────────────

enum Down {
    Frame(String),
    /// Close the satellite's socket.
    Drop,
}

/// Records what a satellite sends and can send anything down, or hang up.
struct FakePrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    to_sat: mpsc::UnboundedSender<Down>,
}

async fn fake_primary() -> FakePrimary {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let (to_sat, mut down) = mpsc::unbounded_channel::<Down>();
    let f2 = Arc::clone(&frames);
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
                continue;
            };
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
                    Some(cmd) = down.recv() => match cmd {
                        Down::Frame(text) => { let _ = ws.send(Message::Text(text)).await; }
                        Down::Drop => break,
                    },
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
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    async fn wait_for(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            if let Some(f) = self.frames().into_iter().find(&pred) {
                return f;
            }
            assert!(
                start.elapsed() < READ_TIMEOUT,
                "waiting for {what}; got {:#?}",
                self.frames()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The satellite's `ClientMsg`s of type `ty`.
    fn client_frames(&self, ty: &str) -> Vec<Value> {
        self.frames()
            .into_iter()
            .filter(|f| f["uplink"] == "client" && f["msg"]["type"] == ty)
            .collect()
    }

    fn send(&self, frame: &UplinkFrame) {
        self.to_sat
            .send(Down::Frame(serde_json::to_string(frame).unwrap()))
            .unwrap();
    }

    fn send_raw(&self, text: String) {
        self.to_sat.send(Down::Frame(text)).unwrap();
    }

    fn hang_up(&self) {
        self.to_sat.send(Down::Drop).unwrap();
    }
}

/// A personal satellite daemon dialing a crafted primary, its queue handle a
/// `Replica` with no run loop: the test holds the receiver and sees every
/// command the handle would give the loop.
struct BareReplica {
    handle: HiddenStoreHandle,
    commands: HandleReceiver,
    _node: SatNode,
}

async fn bare_satellite(fake: &FakePrimary, egress: Egress) -> BareReplica {
    let mode = match egress {
        Egress::Personal => StoreMode::Replica,
        Egress::Work => StoreMode::Off,
    };
    let (handle, commands) = HiddenStoreHandle::channel_for("Example Satellite", mode);
    let node = start_satellite(fake.url(), "tok", SAT, egress, Some(handle.clone()));
    // Its session is up when it has subscribed.
    fake.wait_for("the subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    BareReplica {
        handle,
        commands,
        _node: node,
    }
}

fn entry_of(number: u64, state: ManualState, reason: &str, by: SetBy) -> HiddenEntry {
    HiddenEntry {
        repo: REPO.into(),
        number,
        state,
        reason: reason.into(),
        deferred_to: None,
        set_by: by,
        set_at: ts(START),
        head_sha: format!("sha-{number}"),
        until: None,
        resurface_on_new_head: false,
        target_version: None,
    }
}

// ══ Q2b-1: one set, on every Mac ═════════════════════════════════════════════

#[tokio::test]
async fn a_hold_set_on_the_primary_shows_in_the_personal_satellites_next_perri_state_within_two_seconds(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;
    assert_eq!(sat.queue.group(B), Some(QueueGroup::NeedsYou));

    p.pane(hold(B, "parked until the schema lands"))
        .await
        .expect("accepted");

    eventually("the hold on the satellite", Duration::from_secs(2), || {
        sat.queue.hidden(B).is_some()
    })
    .await;
    let (queue, hidden, curation) = sat.queue.perri_state();
    let facts = hidden
        .iter()
        .find(|r| r.number == B)
        .and_then(|r| r.hidden.clone())
        .expect("B is a hidden row in the satellite's PerriState");
    assert_eq!(facts.state, ManualState::Held);
    assert_eq!(facts.reason, "parked until the schema lands");
    assert_eq!(facts.set_by, SetBy::operator("example-primary"));
    assert!(!queue.iter().any(|r| r.number == B), "B left Needs you");
    assert_eq!(curation.unwrap().store, StoreMode::Replica);
    // The primary says the same, and says it keeps the states.
    assert_eq!(p.queue.hidden(B).unwrap().reason, facts.reason);
    assert_eq!(p.queue.curation().store, StoreMode::Home);
}

#[tokio::test]
async fn a_defer_and_a_perri_hold_set_from_the_satellite_land_on_the_primary_via_that_satellite_and_come_back_down(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;

    // The satellite's pane verb: the operator's label, not the host name.
    let applied = sat
        .queue
        .handle
        .apply(
            defer(A, "ask dave about the widget", Some("dave")),
            SetBy::operator(sat.queue.handle.operator_label()),
        )
        .await
        .expect("the primary accepts it");
    assert_eq!(applied.row_group, QueueGroup::Deferred);

    let e = p.entry(A).expect("the primary keeps it");
    assert_eq!(e.state, ManualState::Deferred);
    assert_eq!(e.reason, "ask dave about the widget");
    assert_eq!(e.deferred_to.as_deref(), Some("dave"));
    assert_eq!(e.set_by.kind, SetByKind::Operator);
    assert_eq!(e.set_by.label, "Example Satellite");
    assert_eq!(e.set_by.via.as_deref(), Some(SAT), "via is the host's name");
    // The primary's audit is the log.
    let audit = p.queue.handle.history(REPO, A).await.expect("history");
    assert_eq!(audit.len(), 1);
    let by = audit[0].set_by.clone().expect("who");
    assert_eq!(
        (by.label.as_str(), by.via.as_deref()),
        ("Example Satellite", Some(SAT))
    );
    let log = std::fs::read_to_string(p.queue.state_dir().join("perri-queue-audit.jsonl"))
        .expect("the primary's audit file");
    assert!(log.contains(&format!("\"via\":\"{SAT}\"")), "{log}");

    // Perri's actor, from the same satellite.
    sat.queue
        .handle
        .apply(hold(W1, "parked by Perri"), SetBy::perri("focus-7"))
        .await
        .expect("accepted");
    let e = p.entry(W1).expect("kept");
    assert_eq!(e.set_by.kind, SetByKind::Perri);
    assert_eq!(e.set_by.label, "focus-7");
    assert_eq!(e.set_by.via.as_deref(), Some(SAT));

    // Both come back down to the satellite, with who and via.
    eventually("both states on the satellite", PATIENT, || {
        sat.queue.mirrored(A).is_some() && sat.queue.mirrored(W1).is_some()
    })
    .await;
    let back = sat.queue.hidden(A).expect("A is hidden on the satellite");
    assert_eq!(back.state, ManualState::Deferred);
    assert_eq!(back.deferred_to.as_deref(), Some("dave"));
    assert_eq!(back.set_by.via.as_deref(), Some(SAT));
    assert_eq!(sat.queue.group(A), Some(QueueGroup::Deferred));
    assert_eq!(sat.queue.hidden(W1).unwrap().set_by, e.set_by);

    // The satellite reads the history through the primary, and wrote no
    // holds file of its own.
    let seen = sat.queue.handle.history(REPO, A).await.expect("history");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].set_by.as_ref().unwrap().via.as_deref(), Some(SAT));
    assert!(!sat.queue.holds_file().exists());
}

#[tokio::test]
async fn a_via_the_satellite_puts_in_its_frame_is_ignored_the_primary_uses_the_uplinks_own_record()
{
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let mut sat = Crafted::admit(&p.rig, &p.enrol(SAT, Egress::Personal), Egress::Personal).await;

    let answer = sat
        .write(
            PerriQueueVerb::Hold,
            B,
            Some("parked"),
            SetBy::operator("Example Satellite").via("some-other-host"),
        )
        .await;
    assert_eq!(outcome_of(&answer), "ok", "{answer:?}");
    let e = p.entry(B).expect("kept");
    assert_eq!(e.set_by.label, "Example Satellite");
    assert_eq!(e.set_by.via.as_deref(), Some(SAT));
}

#[tokio::test]
async fn the_primary_checks_a_forwarded_write_again_and_answers_with_a_code() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let mut sat = Crafted::admit(&p.rig, &p.enrol(SAT, Egress::Personal), Egress::Personal).await;
    let who = || SetBy::operator("Example Satellite");

    // A reason past 140 scalars, a hidden character, no reason, an unknown PR.
    for (reason, number) in [
        (Some("x".repeat(141)), B),
        (Some("a\u{200b}b".to_owned()), B),
        (None, B),
        (Some("parked".to_owned()), 99_999),
    ] {
        let answer = sat
            .write(PerriQueueVerb::Hold, number, reason.as_deref(), who())
            .await;
        assert_ne!(outcome_of(&answer), "ok", "{reason:?} {number}");
    }
    let answer = sat
        .write(PerriQueueVerb::Hold, 99_999, Some("parked"), who())
        .await;
    assert_eq!(outcome_of(&answer), "not_found");
    // An actor that is not a person or Perri: a rule, or the import's absent
    // label, cannot be claimed by a satellite as a rule.
    let answer = sat
        .write(PerriQueueVerb::Hold, B, Some("parked"), SetBy::rule())
        .await;
    assert_eq!(outcome_of(&answer), "invalid_args");
    // A verb this build does not know.
    let answer = sat
        .write(PerriQueueVerb::Unknown, B, Some("parked"), who())
        .await;
    assert_ne!(outcome_of(&answer), "ok");
    assert_eq!(p.entries(), 0, "nothing was applied");
}

// ══ Q2b-2: the primary is the only writer ═════════════════════════════════════

#[tokio::test]
async fn with_no_uplink_a_satellite_write_is_primary_unreachable_and_neither_store_changes() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    // A satellite whose primary it cannot reach.
    let queue = Queue::start(&fake.world, StoreMode::Replica, "Example Satellite", None);
    let _node = start_satellite(
        dead_url(),
        "tok",
        SAT,
        Egress::Personal,
        Some(queue.handle.clone()),
    );
    queue.wait_fetched().await;

    let started = Instant::now();
    let err = queue
        .handle
        .apply(hold(B, "parked"), SetBy::operator("Example Satellite"))
        .await
        .expect_err("nothing keeps the state");
    assert_eq!(err, QueueOpError::PrimaryUnreachable);
    assert_eq!(
        queue.handle.history(REPO, B).await,
        Err(QueueOpError::PrimaryUnreachable)
    );
    assert!(
        started.elapsed() < REPLICA_TIMEOUT,
        "no uplink is known at once, not after the wait"
    );

    // Neither store changed, and the satellite shows B where it was.
    assert_eq!(p.entries(), 0);
    assert!(queue.handle.snapshot().is_empty());
    assert!(!queue.holds_file().exists());
    assert_eq!(queue.group(B), Some(QueueGroup::NeedsYou));
    assert!(queue.hidden(B).is_none());
}

#[tokio::test]
async fn a_write_waiting_on_the_primary_fails_at_once_when_the_uplink_drops_and_applies_nothing() {
    let fake = fake_primary().await;
    let mut sat = bare_satellite(&fake, Egress::Personal).await;

    let h = sat.handle.clone();
    let started = Instant::now();
    let waiting = tokio::spawn(async move {
        h.apply(hold(B, "parked"), SetBy::operator("Example Satellite"))
            .await
    });

    // What went up: the verb and its arguments, the actor as given, an id.
    let sent = fake
        .wait_for("the forwarded write", |f| {
            f["uplink"] == "client" && f["msg"]["type"] == "perri_hidden_write"
        })
        .await;
    let msg = &sent["msg"];
    assert_eq!(msg["op"], "hold");
    assert_eq!(msg["repo"], REPO);
    assert_eq!(msg["number"], B);
    assert_eq!(msg["reason"], "parked");
    assert_eq!(msg["actor"]["kind"], "operator");
    assert_eq!(msg["actor"]["label"], "Example Satellite");
    assert!(msg["actor"].get("via").is_none(), "the primary says via");
    assert!(!msg["request_id"].as_str().unwrap_or("").is_empty());

    fake.hang_up();
    let result = within(waiting).await.unwrap();
    assert_eq!(result, Err(QueueOpError::PrimaryUnreachable));
    assert!(
        started.elapsed() < REPLICA_TIMEOUT,
        "the drop fails it, not the timeout"
    );
    assert!(sat.handle.snapshot().is_empty());
    assert!(
        !matches!(sat.commands.try_recv(), Some(Command::Apply { .. })),
        "the satellite applied nothing itself"
    );
}

#[tokio::test]
async fn the_primarys_ok_is_the_answer_and_the_mirror_changes_only_when_the_primary_sends_its_set()
{
    let fake = fake_primary().await;
    let mut sat = bare_satellite(&fake, Egress::Personal).await;

    let h = sat.handle.clone();
    let write =
        tokio::spawn(async move { h.apply(hold(B, "parked"), SetBy::perri("focus-7")).await });
    let sent = fake
        .wait_for("the forwarded write", |f| {
            f["uplink"] == "client" && f["msg"]["type"] == "perri_hidden_write"
        })
        .await;
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::PerriHiddenWriteResult {
            request_id: sent["msg"]["request_id"].as_str().unwrap().to_owned(),
            outcome: "ok".into(),
            revision: Some(7),
            group: Some(QueueGroup::Held),
        },
    });
    let applied = within(write).await.unwrap().expect("the primary said ok");
    // The primary's revision (7) is not this Mac's own: it is not passed on.
    assert_eq!(
        (applied.row_group, applied.revision),
        (QueueGroup::Held, None)
    );
    assert!(sat.commands.try_recv().is_none(), "nothing applied here");
    assert!(sat.handle.snapshot().is_empty());

    // The set arrives from the primary's own uplink frame, and only then
    // does the satellite's run loop get it.
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::PerriHiddenSync {
            store_revision: 3,
            entries: vec![entry_of(
                B,
                ManualState::Held,
                "parked",
                SetBy::perri("focus-7"),
            )],
        },
    });
    match tokio::time::timeout(READ_TIMEOUT, sat.commands.recv())
        .await
        .expect("a command")
    {
        Some(Command::Sync {
            store_revision,
            entries,
        }) => {
            assert_eq!(store_revision, 3);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].number, B);
        }
        other => panic!(
            "expected a sync for the run loop, got a different command: {}",
            other.is_some()
        ),
    }
}

#[tokio::test]
async fn the_primarys_refusal_reaches_the_satellites_pane_as_the_same_refusal() {
    let fake = fake_primary().await;
    let sat = bare_satellite(&fake, Egress::Personal).await;
    for (word, want) in [
        ("not_found", QueueOpError::NotFound),
        ("not_on_this_mac", QueueOpError::NotOnThisMac),
        ("no_effect_on_checks", QueueOpError::NoEffectOnChecks),
    ] {
        let before = fake.client_frames("perri_hidden_write").len();
        let h = sat.handle.clone();
        let write =
            tokio::spawn(async move { h.apply(hold(B, "parked"), SetBy::operator("x")).await });
        let sent = fake
            .wait_for("the forwarded write", |_| {
                fake.client_frames("perri_hidden_write").len() > before
            })
            .await;
        let _ = sent;
        let id = fake.client_frames("perri_hidden_write")[before]["msg"]["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        fake.send(&UplinkFrame::Server {
            msg: ServerMsg::PerriHiddenWriteResult {
                request_id: id,
                outcome: word.into(),
                revision: None,
                group: None,
            },
        });
        assert_eq!(within(write).await.unwrap(), Err(want), "{word}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_set_is_sent_to_a_satellite_on_admission_and_after_a_change_at_most_every_500_ms() {
    use nostromo::data::perri_curation::store::HiddenStore;
    use nostromo::ipc::hidden_sync::{HiddenSyncFeed, COALESCE};

    // The primary's handle and its feed, as the uplink connection uses them,
    // on the paused clock: no sockets, no wall clock.
    let (handle, rx) = HiddenStoreHandle::channel("example-primary");
    let offer = handle.subscribe_sync().expect("a primary offers its set");
    let mut feed = HiddenSyncFeed::new();
    let acquire = move || Some(offer.clone());
    let mut store = HiddenStore::in_memory();

    // The primary's loop has not published yet: the set is not real, so a
    // satellite admitted now is sent nothing (not an empty set it would take
    // for the operator's).
    let quiet = tokio::time::timeout(Duration::from_secs(60), feed.next(&acquire)).await;
    assert!(quiet.is_err(), "no frame before the first publish");

    // The first publish is the first frame, even when the set is empty.
    rx.publish(&store);
    let first = feed.next(&acquire).await;
    let sent_at = tokio::time::Instant::now();
    match first {
        ServerMsg::PerriHiddenSync {
            store_revision,
            entries,
        } => {
            assert!(entries.is_empty());
            assert_eq!(store_revision, store.store_revision());
        }
        other => panic!("{other:?}"),
    }

    // Three changes inside the window are one frame, with the last set.
    for n in 1..=3 {
        store.put(entry_of(
            n,
            ManualState::Held,
            "parked",
            SetBy::operator("x"),
        ));
        rx.publish(&store);
    }
    let second = feed.next(&acquire).await;
    assert!(tokio::time::Instant::now() - sent_at >= COALESCE);
    match second {
        ServerMsg::PerriHiddenSync {
            store_revision,
            entries,
        } => {
            assert_eq!(entries.len(), 3);
            assert_eq!(store_revision, store.store_revision());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(COALESCE, Duration::from_millis(500));
}

#[tokio::test]
async fn after_a_reconnect_the_whole_set_arrives_on_admission_not_a_delta() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(B, "parked")).await.unwrap();
    p.pane(defer(A, "later", Some("dave"))).await.unwrap();

    let minted = p.enrol(SAT, Egress::Personal);
    let mut first = Crafted::admit(&p.rig, &minted, Egress::Personal).await;
    let (revision, entries) = first.next_sync().await;
    assert_eq!(entries.len(), 2, "the full set on admission");
    assert_eq!(
        revision,
        p.queue
            .handle
            .subscribe_sync()
            .unwrap()
            .borrow()
            .store_revision
    );
    first.close().await;

    // A state changes while the satellite is away.
    p.pane(hold(W1, "parked too")).await.unwrap();

    let mut again = first.reconnect(&p.rig).await;
    let (revision2, entries) = again.next_sync().await;
    assert_eq!(
        entries.len(),
        3,
        "everything, including what changed while away"
    );
    assert!(revision2 > revision);
    let numbers: Vec<u64> = entries.iter().map(|e| e.number).collect();
    for n in [A, B, W1] {
        assert!(numbers.contains(&n), "{numbers:?}");
    }
}

/// A grace period short enough to watch run out in a test.
fn short_grace() -> UplinkTimings {
    UplinkTimings {
        mirror_grace: Duration::from_millis(400),
        ..UplinkTimings::default()
    }
}

#[tokio::test]
async fn a_satellite_cut_off_from_the_primary_shows_held_rows_in_needs_you_after_the_grace_and_hides_them_again_when_the_primary_is_back(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(B, "parked")).await.unwrap();
    p.pane(defer(A, "later", Some("dave"))).await.unwrap();
    let cut = Cut::in_front_of(p.rig.ws_port).await;
    let sat = Replica::join_with(&p, &fake, SAT, None, cut.url(), short_grace()).await;
    eventually("both states on the satellite", PATIENT, || {
        sat.queue.hidden(A).is_some() && sat.queue.hidden(B).is_some()
    })
    .await;
    let live = sat.queue.curation();
    assert_eq!(live.mirror, MirrorState::Live);

    // The network goes and stays gone: past the grace period the satellite no
    // longer trusts its copy, and the rows are where the operator can see them.
    cut.cut();
    eventually("the rows back in Needs you", PATIENT, || {
        sat.queue.curation().mirror == MirrorState::Stale
    })
    .await;
    let (queue, hidden, curation) = sat.queue.perri_state();
    let curation = curation.expect("a curated queue");
    assert_eq!(curation.mirror, MirrorState::Stale);
    assert_ne!(curation.revision, live.revision, "panes are told to redraw");
    for n in [A, B] {
        let row = queue.iter().find(|r| r.number == n);
        assert_eq!(
            row.and_then(|r| r.group),
            Some(QueueGroup::NeedsYou),
            "#{n} shows in Needs you"
        );
        assert!(
            row.unwrap().hidden.is_none(),
            "#{n} carries no manual state"
        );
        assert!(!hidden.iter().any(|r| r.number == n), "#{n} is not hidden");
    }
    // The primary still has them: nothing was written there.
    assert!(p.entry(A).is_some() && p.entry(B).is_some());

    // The network is back: the primary sends its set on admission and the
    // states apply again.
    cut.restore();
    eventually("the states applied again", Duration::from_secs(20), || {
        sat.queue.curation().mirror == MirrorState::Live
            && sat.queue.group(A) == Some(QueueGroup::Deferred)
            && sat
                .queue
                .hidden(B)
                .is_some_and(|h| h.state == ManualState::Held)
    })
    .await;
    assert!(cut.carried() >= 2, "it redialled through the relay");
    let (queue, _, curation) = sat.queue.perri_state();
    assert_eq!(curation.unwrap().mirror, MirrorState::Live);
    assert!(!queue.iter().any(|r| r.number == B), "B left Needs you");
}

#[tokio::test]
async fn a_satellite_that_reconnects_inside_the_grace_period_never_shows_a_held_row() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(B, "parked")).await.unwrap();
    let cut = Cut::in_front_of(p.rig.ws_port).await;
    let timings = UplinkTimings {
        mirror_grace: Duration::from_secs(8),
        ..UplinkTimings::default()
    };
    let sat = Replica::join_with(&p, &fake, SAT, None, cut.url(), timings).await;
    eventually("the hold on the satellite", PATIENT, || {
        sat.queue.hidden(B).is_some()
    })
    .await;

    // Every snapshot the satellite publishes from here on must have B hidden
    // and the mirror live.
    let flicker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut snaps = sat.queue.snap.clone();
    let flag = Arc::clone(&flicker);
    let watcher = tokio::spawn(async move {
        loop {
            {
                let snap = snaps.borrow_and_update();
                if let Some((s, c)) = snap
                    .as_ref()
                    .and_then(|s| s.curation.as_ref().map(|c| (s, c)))
                {
                    let hidden = s.hidden.iter().any(|i| i.number == B && i.hidden.is_some());
                    if !hidden || c.mirror != MirrorState::Live {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
            if snaps.changed().await.is_err() {
                return;
            }
        }
    });

    // The connection drops and the satellite redials (about a second later).
    let before = cut.carried();
    cut.hang_up_all();
    let start = Instant::now();
    while cut.carried() == before {
        assert!(start.elapsed() < PATIENT, "the satellite did not redial");
        assert!(sat.queue.hidden(B).is_some(), "B showed during the gap");
        assert_eq!(sat.queue.curation().mirror, MirrorState::Live);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Back on the primary: a state set now reaches it, so the link is live,
    // and B has been hidden all along.
    eventually("the primary to see it again", PATIENT, || {
        p.rig.hub.router().is_connected(SAT)
    })
    .await;
    p.pane(hold(W1, "parked too")).await.unwrap();
    eventually("the new hold on the satellite", PATIENT, || {
        sat.queue.hidden(W1).is_some()
    })
    .await;
    assert!(sat.queue.hidden(B).is_some());
    assert_eq!(sat.queue.curation().mirror, MirrorState::Live);
    watcher.abort();
    assert!(
        !flicker.load(std::sync::atomic::Ordering::SeqCst),
        "a snapshot showed B or a stale mirror while the uplink was down for less than the grace"
    );
}

// ══ Q2b-3: a work satellite keeps no manual state ═════════════════════════════

#[tokio::test]
async fn a_work_satellite_is_never_sent_a_hidden_sync_on_admission_or_after_a_primary_change() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(B, "SECRET-SHARED-parked")).await.unwrap();

    let mut work = Crafted::admit(&p.rig, &p.enrol(WORK, Egress::Work), Egress::Work).await;
    // A personal satellite beside it, so there is something the primary does
    // send, and a moment known to be after it did.
    let mut control =
        Crafted::admit(&p.rig, &p.enrol(SAT, Egress::Personal), Egress::Personal).await;
    let (_, first) = control.next_sync().await;
    assert_eq!(first.len(), 1);

    p.pane(defer(A, "SECRET-SHARED-later", None)).await.unwrap();
    let (_, second) = control.next_sync().await;
    assert_eq!(second.len(), 2, "the personal satellite is sent the change");

    work.barrier().await;
    control.barrier().await;
    assert!(
        !work.server_msgs().iter().any(is_hidden_frame),
        "a work satellite was sent a manual-state frame: {}",
        work.raw()
    );
    assert!(!work.raw().contains("SECRET-SHARED"), "{}", work.raw());
    assert!(!work.raw().contains("perri_hidden"), "{}", work.raw());
}

#[tokio::test]
async fn a_hidden_write_or_history_a_work_satellite_sends_is_refused_not_on_this_mac() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(A, "kept")).await.unwrap();
    let mut work = Crafted::admit(&p.rig, &p.enrol(WORK, Egress::Work), Egress::Work).await;

    let answer = work
        .write(
            PerriQueueVerb::Hold,
            B,
            Some("SECRET-SHARED-work"),
            SetBy::operator("kobe"),
        )
        .await;
    assert_eq!(outcome_of(&answer), "not_on_this_mac");
    assert!(matches!(
        answer,
        ServerMsg::PerriHiddenWriteResult {
            revision: None,
            group: None,
            ..
        }
    ));
    let answer = work.history(A).await;
    assert_eq!(outcome_of(&answer), "not_on_this_mac");
    match answer {
        ServerMsg::PerriHiddenHistoryResp { entries, .. } => {
            assert!(
                entries.is_empty(),
                "no history leaves the primary for a work Mac"
            )
        }
        other => panic!("{other:?}"),
    }
    assert!(p.entry(B).is_none(), "nothing was applied");
    assert_eq!(p.entries(), 1);
}

#[tokio::test]
async fn a_work_satellite_daemon_refuses_every_write_shows_no_manual_state_and_sends_nothing_up() {
    let fake = fake_primary().await;
    let sat = bare_satellite(&fake, Egress::Work).await;
    assert_eq!(sat.handle.mode(), StoreMode::Off);
    let who = SetBy::operator("kobe");
    for op in [
        hold(B, "SECRET-SHARED-work"),
        defer(B, "SECRET-SHARED-work", Some("dave")),
        ignore(B, "SECRET-SHARED-work"),
        unhide(B),
    ] {
        assert_eq!(
            within(sat.handle.apply(op, who.clone())).await,
            Err(QueueOpError::NotOnThisMac)
        );
    }
    assert_eq!(
        within(sat.handle.history(REPO, B)).await,
        Err(QueueOpError::NotOnThisMac)
    );
    // Nothing went up, and no text of the refused writes is on the uplink.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.client_frames("perri_hidden_write").is_empty());
    assert!(fake.client_frames("perri_hidden_history").is_empty());
    let all = serde_json::to_string(&fake.frames()).unwrap();
    assert!(
        !all.contains("SECRET-SHARED") && !all.contains("perri_hidden"),
        "{all}"
    );
}

#[tokio::test]
async fn a_work_satellites_queue_shows_the_same_prs_with_no_manual_state_and_says_so() {
    // A primary whose states a work Mac must not show.
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    p.pane(hold(B, "parked")).await.unwrap();
    p.pane(defer(A, "later", None)).await.unwrap();
    // Perri's old ignore file sits on the work Mac: it is not imported there.
    let line =
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"old\"}\n";
    let work = WorkNode::join(&p, &fake, WORK, Some(line)).await;
    let file = work.queue.ignore_file();
    let (bytes, mtime) = (
        std::fs::read(&file).unwrap(),
        std::fs::metadata(&file).unwrap().modified().unwrap(),
    );

    // A second fetch, so the first loop's import decision has long been made.
    let before = work.queue.snapshot().generated_at;
    work.queue.refresh.send(()).unwrap();
    eventually("a second fetch", PATIENT, || {
        work.queue.snapshot().generated_at != before
    })
    .await;

    assert_eq!(work.queue.curation().store, StoreMode::Off);
    assert!(work.queue.handle.snapshot().is_empty());
    // Same facts, no manual states: A and B are where GitHub alone puts them.
    assert_eq!(work.queue.group(A), Some(QueueGroup::NeedsYou));
    assert_eq!(work.queue.group(B), Some(QueueGroup::NeedsYou));
    let s = work.queue.snapshot();
    for row in s.items.iter().chain(&s.hidden) {
        if let Some(h) = &row.hidden {
            assert_eq!(
                h.set_by.kind,
                SetByKind::Rule,
                "#{} carries a manual state",
                row.number
            );
        }
    }
    let counts: QueueCounts = work.queue.curation().counts;
    assert_eq!((counts.deferred, counts.ignored), (0, 0));
    // Every write is refused, and the import never ran.
    assert_eq!(
        work.queue
            .handle
            .apply(hold(B, "x"), SetBy::operator("kobe"))
            .await,
        Err(QueueOpError::NotOnThisMac)
    );
    assert!(!work.queue.marker_file().exists());
    assert!(!work.queue.holds_file().exists());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    assert_eq!(p.entries(), 2, "the primary's set is untouched");
}

// ══ Q2b-4: only a satellite's own uplink carries manual-state traffic ═════════

fn forged_sync(revision: u64) -> ServerMsg {
    ServerMsg::PerriHiddenSync {
        store_revision: revision,
        entries: vec![entry_of(
            A,
            ManualState::Ignored,
            "SECRET-SHARED-forged",
            SetBy::operator("mallory"),
        )],
    }
}

fn forged_answers() -> Vec<ServerMsg> {
    vec![
        ServerMsg::PerriHiddenWriteResult {
            request_id: "h1".into(),
            outcome: "ok".into(),
            revision: Some(1),
            group: Some(QueueGroup::Ignored),
        },
        ServerMsg::PerriHiddenHistoryResp {
            request_id: "h2".into(),
            entries: Vec::new(),
            outcome: "ok".into(),
        },
    ]
}

#[tokio::test]
async fn a_hidden_write_or_history_from_a_tcp_peer_a_paired_device_or_a_local_process_is_refused_and_changes_nothing(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let phone = p.rig.mint_device("example-phone");
    let mut tcp = p.rig.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut peers: Vec<(&str, Conn)> = vec![
        ("a TCP peer", tcp),
        (
            "a paired device",
            p.rig.device(&phone.token, &[], vec![]).await,
        ),
        ("a local process", p.rig.unix(vec![], false).await),
        ("the Mac app", p.rig.unix(vec![], true).await),
    ];
    for (who, conn) in peers.iter_mut() {
        let wid = request_id();
        conn.send(&ClientMsg::PerriHiddenWrite {
            request_id: wid.clone(),
            op: PerriQueueVerb::Hold,
            repo: REPO.into(),
            number: B,
            reason: Some("SECRET-SHARED-from-a-peer".into()),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
            actor: SetBy::operator("mallory"),
        })
        .await;
        let answer = conn
            .next_matching("the answer to the write", |m| {
                matches!(m, ServerMsg::PerriHiddenWriteResult { request_id, .. } if *request_id == wid)
            })
            .await;
        let word = outcome_of(&answer);
        assert_ne!(word, "ok", "{who}: {answer:?}");
        assert!(
            !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
            "{who}: a closed code word, got {word:?}"
        );

        let hid = request_id();
        conn.send(&ClientMsg::PerriHiddenHistory {
            request_id: hid.clone(),
            repo: REPO.into(),
            number: B,
        })
        .await;
        let answer = conn
            .next_matching("the answer to the history read", |m| {
                matches!(m, ServerMsg::PerriHiddenHistoryResp { request_id, .. } if *request_id == hid)
            })
            .await;
        assert_ne!(outcome_of(&answer), "ok", "{who}: {answer:?}");
        match answer {
            ServerMsg::PerriHiddenHistoryResp { entries, .. } => assert!(entries.is_empty()),
            _ => unreachable!(),
        }
        // None of it is broadcast to anyone else on the connection either.
        conn.sync().await;
        assert!(
            !conn.take_all().iter().any(is_hidden_frame),
            "{who}: a manual-state frame was broadcast"
        );
    }
    assert_eq!(p.entries(), 0, "nothing changed on the primary");
    assert!(!p.queue.holds_file().exists());
    assert_eq!(p.queue.group(B), Some(QueueGroup::NeedsYou));
}

#[tokio::test]
async fn a_manual_state_frame_sent_as_if_by_the_primary_from_a_tcp_or_local_peer_changes_nothing() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;
    let frames: Vec<String> = std::iter::once(forged_sync(99))
        .chain(forged_answers())
        .map(|m| serde_json::to_string(&m).unwrap())
        .collect();

    let mut tcp = p.rig.tcp_raw().await;
    let mut local = p.rig.unix_raw().await;
    for text in &frames {
        tcp.send_text(text.clone()).await;
        local.send_text(text.clone()).await;
    }
    // A round trip on a fresh connection: the daemon has dealt with them.
    let mut probe = p.rig.unix(vec![], false).await;
    probe.sync().await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(p.entries(), 0);
    assert!(sat.queue.handle.snapshot().is_empty());
    assert!(sat.queue.mirrored(A).is_none());
    assert_eq!(sat.queue.group(A), Some(QueueGroup::NeedsYou));
}

#[tokio::test]
async fn a_hidden_verb_routed_down_to_a_satellite_runs_nothing_and_is_not_forwarded_up() {
    let fake = fake_primary().await;
    let mut sat = bare_satellite(&fake, Egress::Personal).await;
    fake.send(&UplinkFrame::Request {
        id: "route-w".into(),
        msg: ClientMsg::PerriHiddenWrite {
            request_id: "r1".into(),
            op: PerriQueueVerb::Hold,
            repo: REPO.into(),
            number: B,
            reason: Some("SECRET-SHARED-routed".into()),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
            actor: SetBy::operator("mallory"),
        },
        device_id: Some("dev_x".into()),
        replay_end: false,
    });
    fake.send(&UplinkFrame::Request {
        id: "route-h".into(),
        msg: ClientMsg::PerriHiddenHistory {
            request_id: "r2".into(),
            repo: REPO.into(),
            number: B,
        },
        device_id: Some("dev_x".into()),
        replay_end: false,
    });
    // A real read after them, answered: the satellite is alive and has dealt
    // with the earlier two.
    fake.send(&UplinkFrame::Request {
        id: "read1".into(),
        msg: ClientMsg::SessionList { host: None },
        device_id: None,
        replay_end: false,
    });
    fake.wait_for("the reply to the real read", |f| {
        f["uplink"] == "reply" && f["id"] == "read1"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let replies: Vec<Value> = fake
        .frames()
        .into_iter()
        .filter(|f| f["uplink"] == "reply" && f["id"] != "read1")
        .collect();
    for r in &replies {
        let msg: ServerMsg = serde_json::from_value(r["msg"].clone()).unwrap();
        assert!(
            !is_hidden_frame(&msg) || outcome_of(&msg) != "ok",
            "a routed hidden verb succeeded: {r}"
        );
    }
    assert!(
        fake.client_frames("perri_hidden_write").is_empty(),
        "the satellite forwarded a routed write up"
    );
    assert!(sat.commands.try_recv().is_none());
    assert!(sat.handle.snapshot().is_empty());
    assert!(!serde_json::to_string(&fake.frames())
        .unwrap()
        .contains("SECRET-SHARED-routed"));
}

#[tokio::test]
async fn a_satellite_cannot_publish_or_reply_a_manual_state_frame_into_the_primarys_broadcast() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let mut forger = Crafted::admit(
        &p.rig,
        &p.enrol("example-forger", Egress::Personal),
        Egress::Personal,
    )
    .await;
    forger.next_sync().await; // its own admission set
    let mut other = Crafted::admit(&p.rig, &p.enrol(SAT, Egress::Personal), Egress::Personal).await;
    other.next_sync().await;
    let mut watcher = p.rig.unix(vec![], true).await;
    let mut device = {
        let phone = p.rig.mint_device("example-phone");
        p.rig.device(&phone.token, &[], vec![]).await
    };

    forger.publish(&forged_sync(99)).await;
    for answer in forged_answers() {
        forger.publish(&answer).await;
        forger.reply("any-id", &answer).await;
    }
    // A frame it may publish, after them: once it is seen, the forged ones
    // (sent first, on the same socket) were dealt with.
    forger
        .publish(&ServerMsg::MotherJobs {
            jobs: vec![serde_json::from_value(json!({
                "id": "0123456789abcdef", "state": "awaiting", "title": "a job",
                "repo": "/code/blog", "activity": "gate_hold",
            }))
            .unwrap()],
            host: Some("example-forger".into()),
        })
        .await;
    watcher
        .next_matching("the later frame", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await;
    watcher.sync().await;
    device.sync().await;
    other.barrier().await;

    for (who, frames) in [
        ("the local watcher", watcher.take_all()),
        ("a paired device", device.take_all()),
        ("another satellite", other.server_msgs()),
    ] {
        assert!(
            !frames.iter().any(is_hidden_frame),
            "{who} was sent a forged manual-state frame: {frames:?}"
        );
    }
    assert!(!other.raw().contains("SECRET-SHARED-forged"));
    assert_eq!(p.entries(), 0, "the primary's set is untouched");
}

#[tokio::test]
async fn only_the_satellites_own_uplink_delivers_a_manual_state_set_to_its_replica() {
    let fake = fake_primary().await;
    let mut sat = bare_satellite(&fake, Egress::Personal).await;

    // The same frame in every wrong envelope, and bare.
    fake.send(&UplinkFrame::Publish {
        msg: forged_sync(99),
    });
    fake.send(&UplinkFrame::Reply {
        id: "x".into(),
        msg: forged_sync(98),
    });
    fake.send(&UplinkFrame::ActReply {
        msg: forged_sync(97),
    });
    fake.send_raw(serde_json::to_string(&forged_sync(96)).unwrap());
    // An answer to a request nobody made.
    for answer in forged_answers() {
        fake.send(&UplinkFrame::Server { msg: answer });
    }
    // Then the real thing.
    fake.send(&UplinkFrame::Server {
        msg: ServerMsg::PerriHiddenSync {
            store_revision: 5,
            entries: vec![entry_of(
                B,
                ManualState::Held,
                "parked",
                SetBy::operator("example-primary"),
            )],
        },
    });
    match tokio::time::timeout(READ_TIMEOUT, sat.commands.recv())
        .await
        .expect("a command")
    {
        Some(Command::Sync {
            store_revision,
            entries,
        }) => {
            assert_eq!(store_revision, 5, "the first set the run loop was given");
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].reason, "parked");
        }
        _ => panic!("the run loop was given something other than the real sync"),
    }
    assert!(
        sat.commands.try_recv().is_none(),
        "nothing else reached the loop"
    );
}

#[tokio::test]
async fn a_work_satellite_that_is_somehow_sent_a_set_drops_it() {
    let fake = fake_primary().await;
    let mut sat = bare_satellite(&fake, Egress::Work).await;
    fake.send(&UplinkFrame::Server {
        msg: forged_sync(5),
    });
    // The uplink is alive and in order after it: a read is still answered
    // (a work satellite answers no reads, so use the next frame it sends).
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(sat.commands.try_recv().is_none());
    assert!(sat.handle.snapshot().is_empty());
}

#[test]
fn no_manual_state_frame_can_leave_a_work_host() {
    let tags = SensitiveTags::in_memory();
    let mut frames = vec![forged_sync(3)];
    frames.extend(forged_answers());
    frames.push(ServerMsg::PerriHiddenWriteResult {
        request_id: "SECRET-SHARED-id".into(),
        outcome: "SECRET-SHARED-outcome".into(),
        revision: Some(1),
        group: None,
    });
    for frame in frames {
        assert!(
            redact_for_uplink_metadata(frame.clone(), &[7u8; 32], &tags).is_none(),
            "{frame:?} was published by a work host"
        );
    }
}

// ══ Q2b-5: the same facts give the same queue on every Mac ════════════════════

/// A queue source's state, driven by hand (no run loop), as
/// `tests/perri_curation_manual.rs` does.
struct Mini {
    source: PerriQueueNativeSource,
    client: GithubClient,
    suppress: Arc<Mutex<SuppressStore>>,
    caches: QueueCaches,
    clock: Arc<FixedClock>,
    dir: TempDir,
}

impl Mini {
    fn new(mode: StoreMode) -> Mini {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts,
            "github.com:\n  oauth_token: test-token\n  user: operator\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");
        let config = Config {
            github_token_path: Some(hosts.clone()),
            perri_state: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let client = GithubClient::new(Some(&hosts)).unwrap();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            Duration::from_secs(900),
        )));
        let state = dir.path().join("state");
        let clock = Arc::new(FixedClock::new(ts(START), Tz::UTC));
        let caches = QueueCaches {
            revision: RevisionTracker::load(&state),
            manual: ManualStates::for_mode(mode, &state, clock.clone()),
            ..Default::default()
        };
        Mini {
            source: PerriQueueNativeSource::new(config),
            client,
            suppress,
            caches,
            clock,
            dir,
        }
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    async fn poll(&mut self) {
        self.source
            .fetch(&self.client, ME, &mut self.caches, &self.suppress)
            .await
            .expect("fetch");
    }

    fn render(&mut self) -> (BTreeMap<u64, Option<QueueGroup>>, QueueCuration) {
        let r = render_with_suppression(&mut self.caches, ME, &self.suppress);
        (
            r.visible
                .iter()
                .chain(&r.hidden)
                .map(|i| (i.number, i.group))
                .collect(),
            r.curation,
        )
    }

    fn apply(&mut self, op: QueueOp, actor: SetBy) {
        apply_queue_op(&mut self.caches, ME, &self.suppress, &op, &actor).expect("accepted");
    }

    /// What the primary's `PerriHiddenSync` would carry, handed to a replica.
    fn receive_from(&mut self, primary: &Mini) {
        self.caches.manual.store.replace_mirror(
            primary.caches.manual.store.entries().to_vec(),
            primary.caches.manual.store.store_revision(),
        );
    }
}

#[tokio::test]
async fn a_replica_with_no_set_from_the_primary_says_its_mirror_is_stale_and_live_once_it_has_one_while_a_home_and_a_work_mac_are_always_live(
) {
    let _fake = Fake::new().await;
    let (mut primary, mut replica, mut work) = (
        Mini::new(StoreMode::Home),
        Mini::new(StoreMode::Replica),
        Mini::new(StoreMode::Off),
    );
    for m in [&mut primary, &mut replica, &mut work] {
        m.poll().await;
    }
    primary.apply(hold(B, "parked"), SetBy::operator("example-primary"));

    // The primary's set has not arrived: no manual state applies, and the
    // curation says so.
    let (groups, curation) = replica.render();
    assert_eq!(curation.mirror, MirrorState::Stale);
    assert_eq!(groups[&B], Some(QueueGroup::NeedsYou));
    assert_eq!(
        serde_json::to_value(curation).unwrap()["mirror"],
        "stale",
        "the word is on the wire"
    );

    // The set arrives: live, and the hold applies.
    replica.receive_from(&primary);
    let (groups, curation) = replica.render();
    assert_eq!(curation.mirror, MirrorState::Live);
    assert_eq!(groups[&B], Some(QueueGroup::Held));
    assert!(serde_json::to_value(curation)
        .unwrap()
        .get("mirror")
        .is_none());

    // A Mac that keeps its own states, and a Mac that keeps none, are live,
    // and say nothing.
    for (name, mac) in [("home", &mut primary), ("work", &mut work)] {
        let (_, curation) = mac.render();
        assert_eq!(curation.mirror, MirrorState::Live, "{name}");
        assert!(
            serde_json::to_value(curation)
                .unwrap()
                .get("mirror")
                .is_none(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_same_pr_on_the_primary_and_a_replica_lands_in_the_same_group_with_the_same_counts_and_store_revision(
) {
    let _fake = Fake::new().await;
    let (mut primary, mut replica) = (Mini::new(StoreMode::Home), Mini::new(StoreMode::Replica));
    primary.poll().await;
    replica.poll().await;
    let (pg, pc) = primary.render();
    let (rg, rc) = replica.render();
    assert_eq!(pg, rg, "the same GitHub facts, the same groups");
    assert_eq!(pc.counts, rc.counts);
    assert_eq!((pc.store, rc.store), (StoreMode::Home, StoreMode::Replica));
    assert_eq!(pg[&B], Some(QueueGroup::NeedsYou));

    // A state is set on the primary and the set goes to the replica.
    primary.apply(hold(B, "parked"), SetBy::operator("example-primary"));
    primary.apply(
        defer(A, "later", Some("dave")),
        SetBy::operator("example-primary"),
    );
    replica.receive_from(&primary);
    let (pg1, pc1) = primary.render();
    let (rg1, rc1) = replica.render();

    assert_eq!(pg1[&B], Some(QueueGroup::Held));
    assert_eq!(pg1[&A], Some(QueueGroup::Deferred));
    assert_eq!(pg1, rg1, "the same group for every PR on both Macs");
    assert_eq!(pc1.counts, rc1.counts, "and the same counts");
    assert_eq!((pc1.counts.deferred, pc1.counts.needs_you), (1, 0));
    assert_eq!(
        replica.caches.manual.store.store_revision(),
        primary.caches.manual.store.store_revision(),
        "the replica carries the primary's change counter"
    );
    assert!(replica.caches.manual.store.store_revision() > 0);
    // Each Mac's own revision moved when the states changed.
    assert!(
        pc1.revision > pc.revision,
        "{} > {}",
        pc1.revision,
        pc.revision
    );
    assert!(
        rc1.revision > rc.revision,
        "{} > {}",
        rc1.revision,
        rc.revision
    );
}

#[tokio::test]
async fn a_changed_store_revision_moves_the_queue_revision_even_when_the_rows_look_the_same() {
    let _fake = Fake::new().await;
    let mut primary = Mini::new(StoreMode::Home);
    let mut replica = Mini::new(StoreMode::Replica);
    primary.poll().await;
    replica.poll().await;
    primary.apply(hold(B, "parked"), SetBy::operator("example-primary"));
    let entries = primary.caches.manual.store.entries().to_vec();

    replica
        .caches
        .manual
        .store
        .replace_mirror(entries.clone(), 1);
    let (_, first) = replica.render();
    // Cleared and set again on the primary: the same set, a later counter.
    replica
        .caches
        .manual
        .store
        .replace_mirror(entries.clone(), 3);
    let (_, second) = replica.render();
    assert!(
        second.revision > first.revision,
        "a Mac that missed the middle changes must still see \"something changed\""
    );
    // The same set and counter again is no change.
    replica.caches.manual.store.replace_mirror(entries, 3);
    let (_, third) = replica.render();
    assert_eq!(third.revision, second.revision);
}

#[tokio::test]
async fn both_real_macs_show_the_same_groups_and_counts_once_a_state_has_gone_round() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;
    assert_eq!(p.queue.groups(), sat.queue.groups(), "before any state");
    let (rev_before_p, rev_before_s) = (p.queue.curation().revision, sat.queue.curation().revision);

    p.pane(hold(B, "parked")).await.unwrap();
    sat.queue
        .handle
        .apply(
            defer(A, "later", Some("dave")),
            SetBy::operator("Example Satellite"),
        )
        .await
        .unwrap();
    eventually("both Macs to agree", PATIENT, || {
        sat.queue.group(B) == Some(QueueGroup::Held)
            && sat.queue.group(A) == Some(QueueGroup::Deferred)
            && p.queue.group(A) == Some(QueueGroup::Deferred)
    })
    .await;

    assert_eq!(p.queue.groups(), sat.queue.groups());
    assert_eq!(p.queue.curation().counts, sat.queue.curation().counts);
    assert!(p.queue.curation().revision > rev_before_p);
    assert!(sat.queue.curation().revision > rev_before_s);
    // The primary's sync carries the counter the primary keeps.
    let mut watcher = Crafted::admit(
        &p.rig,
        &p.enrol("example-watcher", Egress::Personal),
        Egress::Personal,
    )
    .await;
    let (revision, entries) = watcher.next_sync().await;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        revision,
        p.queue
            .handle
            .subscribe_sync()
            .unwrap()
            .borrow()
            .store_revision
    );
}

// ══ Q2b-6: two writes at once ═════════════════════════════════════════════════

#[tokio::test]
async fn when_the_primary_and_the_satellite_write_in_turn_the_later_one_wins_on_both_macs_and_all_are_in_the_history(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;

    p.pane(defer(B, "ask dave", Some("dave"))).await.unwrap();
    sat.queue
        .handle
        .apply(hold(B, "Perri parked it"), SetBy::perri("focus-7"))
        .await
        .unwrap();
    eventually("the hold on both", PATIENT, || {
        sat.queue.group(B) == Some(QueueGroup::Held) && p.queue.group(B) == Some(QueueGroup::Held)
    })
    .await;
    p.pane(ignore(B, "not mine after all")).await.unwrap();
    eventually("the ignore on both", PATIENT, || {
        sat.queue.group(B) == Some(QueueGroup::Ignored)
            && p.queue.group(B) == Some(QueueGroup::Ignored)
    })
    .await;
    assert_eq!(sat.queue.hidden(B).unwrap().reason, "not mine after all");

    for handle in [&p.queue.handle, &sat.queue.handle] {
        let history = handle.history(REPO, B).await.expect("history");
        let states: Vec<_> = history.iter().map(|e| e.state).collect();
        assert_eq!(
            states,
            [
                Some(ManualState::Ignored),
                Some(ManualState::Held),
                Some(ManualState::Deferred)
            ],
            "newest first, all three, whichever Mac asks"
        );
        assert_eq!(
            history[1].set_by.as_ref().unwrap().via.as_deref(),
            Some(SAT)
        );
        assert_eq!(history[2].set_by.as_ref().unwrap().via, None);
    }
}

#[tokio::test]
async fn two_writes_racing_end_with_one_state_the_later_on_both_macs_and_both_in_the_history() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, None).await;

    let (from_primary, from_satellite) = tokio::join!(
        p.pane(defer(B, "primary pane", Some("dave"))),
        sat.queue
            .handle
            .apply(hold(B, "satellite Perri"), SetBy::perri("focus-7")),
    );
    from_primary.expect("accepted");
    from_satellite.expect("accepted");

    // The primary serialised them: its newest history line is the winner.
    let history = p.queue.handle.history(REPO, B).await.unwrap();
    assert_eq!(history.len(), 2, "both writes are in the history");
    let winner = history[0].state.expect("the winner's state");
    assert_ne!(
        history[1].state,
        Some(winner),
        "and they are different writes"
    );
    assert_eq!(p.entry(B).unwrap().state, winner);

    // Both Macs end on it.
    eventually("the satellite to show the winner", PATIENT, || {
        sat.queue.hidden(B).map(|h| h.state) == Some(winner)
    })
    .await;
    assert_eq!(p.queue.hidden(B).unwrap().state, winner);
    assert_eq!(p.queue.group(B), sat.queue.group(B));
    assert_eq!(sat.queue.mirrored(B), p.entry(B));
}

// ══ Q2b-7: Perri's old ignore file, imported through the primary ══════════════

const IGNORE_FILE_TEXT: &str = concat!(
    r#"{"repo":"example-org/app","number":121,"head":"sha-h1","reason":"major bump, wait for notes"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":122,"head":"sha-h2","reason":"actions pin"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":124,"head":"sha-old","reason":"out of date"}"#,
    "\n",
);

#[tokio::test]
async fn a_personal_satellites_ignore_file_is_applied_through_the_primary_marked_after_and_left_as_it_was(
) {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    // A state already on the primary, so the satellite's arrival of the set
    // is something the test can see.
    p.pane(hold(B, "parked")).await.unwrap();
    let sat = Replica::join(&p, &fake, SAT, Some(IGNORE_FILE_TEXT)).await;
    let file = sat.queue.ignore_file();
    let (bytes, mtime) = (
        std::fs::read(&file).unwrap(),
        std::fs::metadata(&file).unwrap().modified().unwrap(),
    );
    assert!(
        !sat.queue.marker_file().exists(),
        "nothing is marked before it is accepted"
    );

    eventually("the satellite to have the primary's set", PATIENT, || {
        sat.queue.hidden(B).is_some()
    })
    .await;
    // If the first fetch beat the set to the satellite the import waited for
    // it; the next fetch asks again.
    sat.queue.refresh.send(()).unwrap();
    eventually("the import on the primary", PATIENT, || {
        p.entry(H1).is_some() && p.entry(H2).is_some()
    })
    .await;

    for (n, reason) in [(H1, "major bump, wait for notes"), (H2, "actions pin")] {
        let e = p.entry(n).unwrap();
        assert_eq!(e.state, ManualState::Ignored, "#{n}");
        assert_eq!(e.reason, reason);
        assert_eq!(e.set_by.kind, SetByKind::Import, "#{n}");
        assert_eq!(
            e.set_by.via.as_deref(),
            Some(SAT),
            "#{n}: through the satellite"
        );
        assert!(
            e.resurface_on_new_head,
            "#{n}: a new head still brings it back"
        );
    }
    assert!(
        p.entry(124).is_none(),
        "a line whose head moved is not imported"
    );

    // The marker: set once the primary has accepted, counting what it took.
    eventually("the marker", PATIENT, || sat.queue.marker_file().exists()).await;
    let marker: Value =
        serde_json::from_str(&std::fs::read_to_string(sat.queue.marker_file()).unwrap()).unwrap();
    assert_eq!(marker["imported"], 2);
    // The states come back down: the satellite's rows say so.
    eventually("the ignores on the satellite", PATIENT, || {
        [H1, H2].iter().all(|n| {
            sat.queue.hidden(*n).is_some_and(|h| {
                h.state == ManualState::Ignored && h.set_by.kind == SetByKind::Import
            })
        })
    })
    .await;

    // Once only: another fetch sends nothing more.
    let before = sat.queue.snapshot().generated_at;
    sat.queue.refresh.send(()).unwrap();
    eventually("another fetch", PATIENT, || {
        sat.queue.snapshot().generated_at != before
    })
    .await;
    assert_eq!(p.queue.handle.history(REPO, H1).await.unwrap().len(), 1);

    // Perri's file: the same bytes and mtime, and nothing written beside it
    // on the satellite but the marker.
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    assert!(!sat.queue.holds_file().exists());
}

#[tokio::test]
async fn with_no_primary_in_reach_the_ignore_file_is_not_marked_and_not_touched() {
    let fake = Fake::new().await;
    let queue = Queue::start(
        &fake.world,
        StoreMode::Replica,
        "Example Satellite",
        Some(IGNORE_FILE_TEXT),
    );
    let _node = start_satellite(
        dead_url(),
        "tok",
        SAT,
        Egress::Personal,
        Some(queue.handle.clone()),
    );
    queue.wait_fetched().await;
    let file = queue.ignore_file();
    let (bytes, mtime) = (
        std::fs::read(&file).unwrap(),
        std::fs::metadata(&file).unwrap().modified().unwrap(),
    );
    for _ in 0..2 {
        let before = queue.snapshot().generated_at;
        queue.refresh.send(()).unwrap();
        eventually("another fetch", PATIENT, || {
            queue.snapshot().generated_at != before
        })
        .await;
    }
    assert!(
        !queue.marker_file().exists(),
        "an import nobody accepted is not marked"
    );
    assert!(!queue.holds_file().exists());
    assert!(queue.handle.snapshot().is_empty());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
}

/// A way up to a primary that lives in the same test: requests are queued for
/// `serve` to apply on a primary's caches.  It accepts `accept` requests and
/// then behaves like a dropped uplink.
struct Loopback {
    accept: Mutex<usize>,
    pending: Mutex<VecDeque<(String, QueueOp, SetBy)>>,
    marker: PathBuf,
    marker_seen_early: Mutex<bool>,
    /// PR numbers the primary answers with a fixed outcome code instead of
    /// applying the op (a primary that is not running the queue, cannot save,
    /// has not fetched the PR, or speaks a newer protocol).
    answers: BTreeMap<u64, String>,
}

impl Loopback {
    fn new(accept: usize, marker: PathBuf) -> Arc<Loopback> {
        Loopback::answering(accept, marker, &[])
    }

    /// Accepts every request; answers `code` for each `(number, code)` given.
    fn answering(accept: usize, marker: PathBuf, answers: &[(u64, &str)]) -> Arc<Loopback> {
        Arc::new(Loopback {
            accept: Mutex::new(accept),
            pending: Mutex::new(VecDeque::new()),
            marker,
            marker_seen_early: Mutex::new(false),
            answers: answers.iter().map(|(n, c)| (*n, (*c).to_owned())).collect(),
        })
    }
}

impl PrimaryLink for Loopback {
    fn send(&self, request: ReplicaRequest) -> bool {
        // Nothing may be marked while the primary has not yet accepted all.
        if self.marker.exists() {
            *self.marker_seen_early.lock().unwrap() = true;
        }
        {
            let mut left = self.accept.lock().unwrap();
            if *left == 0 {
                return false;
            }
            *left -= 1;
        }
        match request {
            ReplicaRequest::Write {
                request_id,
                op,
                actor,
            } => self
                .pending
                .lock()
                .unwrap()
                .push_back((request_id, op, actor)),
            ReplicaRequest::History { .. } => return false,
        }
        true
    }
}

/// The primary's end of a [`Loopback`]: apply what is asked, answer it.
async fn serve(l: &Loopback, link: &ReplicaLink, primary: &mut Mini) {
    loop {
        let next = l.pending.lock().unwrap().pop_front();
        match next {
            Some((id, op, actor)) => {
                if let Some(code) = l.answers.get(&op.pr().1) {
                    link.answer(
                        &id,
                        ReplicaAnswer::Write {
                            outcome: code.clone(),
                            revision: None,
                            group: None,
                        },
                    );
                    continue;
                }
                let answer = match apply_queue_op(
                    &mut primary.caches,
                    ME,
                    &primary.suppress,
                    &op,
                    &actor.via("example-satellite"),
                ) {
                    Ok((applied, _)) => ReplicaAnswer::Write {
                        outcome: "ok".into(),
                        revision: applied.revision,
                        group: Some(applied.row_group),
                    },
                    Err(e) => ReplicaAnswer::Write {
                        outcome: e.code().into(),
                        revision: None,
                        group: None,
                    },
                };
                link.answer(&id, answer);
            }
            None => tokio::task::yield_now().await,
        }
    }
}

/// One start of a replica daemon's import (`import::run_replica`), the primary
/// answering through `link`.
async fn replica_import(
    replica: &mut Mini,
    primary: &mut Mini,
    link: &Arc<ReplicaLink>,
    way: &Arc<Loopback>,
) -> ImportOutcome {
    let dir = replica.dir.path().to_path_buf();
    tokio::select! {
        outcome = import::run_replica(&replica.client, ME, &mut replica.caches, &dir, link) => outcome,
        _ = serve(way, link, primary) => unreachable!("the primary's loop never ends"),
    }
}

/// A fresh start of a replica daemon: its store is read again from disk, and
/// the primary's set arrives (empty here).
fn restart_replica(replica: &mut Mini) {
    let state = replica.state();
    replica.caches.manual =
        ManualStates::for_mode(StoreMode::Replica, &state, replica.clock.clone());
    replica.caches.manual.store.replace_mirror(Vec::new(), 0);
}

#[tokio::test]
async fn an_import_the_primary_could_not_take_leaves_no_marker_and_is_retried_at_the_next_start() {
    let _fake = Fake::new().await;
    let mut replica = Mini::new(StoreMode::Replica);
    let mut primary = Mini::new(StoreMode::Home);
    replica.poll().await;
    primary.poll().await;
    replica.caches.manual.store.replace_mirror(Vec::new(), 0);
    let file = replica.dir.path().join("ignore.jsonl");
    std::fs::write(&file, IGNORE_FILE_TEXT).unwrap();
    let (bytes, mtime) = (
        std::fs::read(&file).unwrap(),
        std::fs::metadata(&file).unwrap().modified().unwrap(),
    );
    let marker = replica.state().join(IMPORT_MARKER_FILE);

    // First start: no uplink at all.
    let link = Arc::new(ReplicaLink::default());
    let down = Loopback::new(0, marker.clone());
    let way: Arc<dyn PrimaryLink> = down.clone();
    link.attach(way);
    let out = replica_import(&mut replica, &mut primary, &link, &down).await;
    assert!(!out.ran, "{out:?}");
    assert_eq!(out.imported, 0);
    assert!(replica.caches.manual.store.import_done().is_none());
    assert!(!marker.exists());
    assert!(primary.caches.manual.store.entries().is_empty());

    // Second start: the primary takes the first line and then goes away.
    restart_replica(&mut replica);
    let link = Arc::new(ReplicaLink::default());
    let half = Loopback::new(1, marker.clone());
    let way: Arc<dyn PrimaryLink> = half.clone();
    link.attach(way);
    let out = replica_import(&mut replica, &mut primary, &link, &half).await;
    assert!(
        !out.ran,
        "a half-accepted import is not a finished one: {out:?}"
    );
    assert!(!marker.exists());
    assert_eq!(primary.caches.manual.store.entries().len(), 1);

    // Third start: the primary is there.  The file is read again, the lines
    // go through, and only then is the marker set.
    restart_replica(&mut replica);
    let link = Arc::new(ReplicaLink::default());
    let up = Loopback::new(100, marker.clone());
    let way: Arc<dyn PrimaryLink> = up.clone();
    link.attach(way);
    let out = replica_import(&mut replica, &mut primary, &link, &up).await;
    assert!(out.ran, "{out:?}");
    assert!(out.imported >= 1);
    assert!(marker.exists(), "marked once the primary accepted");
    assert!(
        !*up.marker_seen_early.lock().unwrap(),
        "the marker was there before the last line was accepted"
    );
    for n in [H1, H2] {
        let e = primary.caches.manual.store.get(REPO, n).expect("imported");
        assert_eq!(e.state, ManualState::Ignored);
        assert_eq!(e.set_by.kind, SetByKind::Import);
        assert_eq!(e.set_by.via.as_deref(), Some("example-satellite"));
    }
    assert!(primary.caches.manual.store.get(REPO, 124).is_none());

    // A fourth start does nothing: it was marked.
    restart_replica(&mut replica);
    let link = Arc::new(ReplicaLink::default());
    let again = Loopback::new(100, marker.clone());
    let way: Arc<dyn PrimaryLink> = again.clone();
    link.attach(way);
    let out = replica_import(&mut replica, &mut primary, &link, &again).await;
    assert_eq!(out, ImportOutcome::default());
    assert!(again.pending.lock().unwrap().is_empty());

    assert_eq!(
        std::fs::read(&file).unwrap(),
        bytes,
        "Perri's file is never changed"
    );
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    assert!(!replica.state().join(HOLDS_FILE).exists());
}

/// A replica daemon with Perri's ignore file, ready to import: returns the
/// replica, a primary, the file and its bytes and mtime.
async fn import_world() -> (Mini, Mini, PathBuf, Vec<u8>, std::time::SystemTime) {
    let mut replica = Mini::new(StoreMode::Replica);
    let mut primary = Mini::new(StoreMode::Home);
    replica.poll().await;
    primary.poll().await;
    replica.caches.manual.store.replace_mirror(Vec::new(), 0);
    let file = replica.dir.path().join("ignore.jsonl");
    std::fs::write(&file, IGNORE_FILE_TEXT).unwrap();
    let (bytes, mtime) = (
        std::fs::read(&file).unwrap(),
        std::fs::metadata(&file).unwrap().modified().unwrap(),
    );
    (replica, primary, file, bytes, mtime)
}

/// One start of the replica's import against a primary that answers `answers`
/// itself and takes everything else.
async fn import_start_answering(
    replica: &mut Mini,
    primary: &mut Mini,
    answers: &[(u64, &str)],
) -> (ImportOutcome, Arc<Loopback>) {
    let marker = replica.state().join(IMPORT_MARKER_FILE);
    let link = Arc::new(ReplicaLink::default());
    let way = Loopback::answering(100, marker, answers);
    let dyn_way: Arc<dyn PrimaryLink> = way.clone();
    link.attach(dyn_way);
    let out = replica_import(replica, primary, &link, &way).await;
    (out, way)
}

#[tokio::test]
async fn an_answer_that_is_not_a_final_one_for_a_line_leaves_no_marker_and_the_next_start_imports_it(
) {
    // The primary is not running the queue, could not save, has not fetched
    // the PR yet, or answered in words this build does not know: not an
    // answer about the line, so nothing is marked and the file stays as it was.
    for code in ["perri_off", "not_saved", "not_found", "teleported"] {
        let _fake = Fake::new().await;
        let (mut replica, mut primary, file, bytes, mtime) = import_world().await;
        let marker = replica.state().join(IMPORT_MARKER_FILE);

        // The primary takes the first line and gives `code` for the second.
        let (out, way) = import_start_answering(&mut replica, &mut primary, &[(H2, code)]).await;
        assert!(!out.ran, "{code}: {out:?}");
        assert!(out.retry.is_some(), "{code}: {out:?}");
        assert!(!marker.exists(), "{code}: nothing is marked");
        assert!(
            replica.caches.manual.store.import_done().is_none(),
            "{code}"
        );
        assert!(
            !*way.marker_seen_early.lock().unwrap(),
            "{code}: marked while the primary still owed an answer"
        );
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "{code}");
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            mtime,
            "{code}"
        );
        assert!(
            primary.caches.manual.store.get(REPO, H2).is_none(),
            "{code}"
        );

        // The next start, with a primary that answers every line: it is
        // imported, and only now marked.
        restart_replica(&mut replica);
        let (out, way) = import_start_answering(&mut replica, &mut primary, &[]).await;
        assert!(out.ran, "{code}: {out:?}");
        assert!(out.retry.is_none(), "{code}: {out:?}");
        assert!(marker.exists(), "{code}: marked once the primary answered");
        assert!(!*way.marker_seen_early.lock().unwrap(), "{code}");
        for n in [H1, H2] {
            assert!(
                primary.caches.manual.store.get(REPO, n).is_some(),
                "{code} #{n}"
            );
        }

        // Once: a start after that does nothing.
        restart_replica(&mut replica);
        let (out, way) = import_start_answering(&mut replica, &mut primary, &[]).await;
        assert_eq!(out, ImportOutcome::default(), "{code}");
        assert!(way.pending.lock().unwrap().is_empty(), "{code}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "{code}");
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            mtime,
            "{code}"
        );
    }
}

#[tokio::test]
async fn a_final_refusal_of_one_line_is_counted_skipped_and_the_marker_is_still_set() {
    let _fake = Fake::new().await;
    let (mut replica, mut primary, file, bytes, _) = import_world().await;
    let marker = replica.state().join(IMPORT_MARKER_FILE);

    // The primary refuses the second line for good (invalid arguments).
    let (out, way) =
        import_start_answering(&mut replica, &mut primary, &[(H2, "invalid_args")]).await;
    assert!(out.ran, "{out:?}");
    assert!(out.retry.is_none(), "{out:?}");
    assert_eq!(out.imported, 1);
    // That line, and the one whose head had moved.
    assert_eq!(out.skipped, 2);
    assert!(marker.exists());
    assert!(!*way.marker_seen_early.lock().unwrap());
    assert!(primary.caches.manual.store.get(REPO, H1).is_some());
    assert!(primary.caches.manual.store.get(REPO, H2).is_none());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);

    // Not asked again at the next start.
    restart_replica(&mut replica);
    let (out, way) = import_start_answering(&mut replica, &mut primary, &[]).await;
    assert_eq!(out, ImportOutcome::default());
    assert!(way.pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_line_whose_state_the_primary_already_has_is_skipped_and_does_not_hold_the_marker_back() {
    let _fake = Fake::new().await;
    let (mut replica, mut primary, _, _, _) = import_world().await;
    let marker = replica.state().join(IMPORT_MARKER_FILE);
    // The primary's set already carries a state for the first line.
    replica.caches.manual.store.replace_mirror(
        vec![entry_of(
            H1,
            ManualState::Held,
            "parked by hand",
            SetBy::operator("example-primary"),
        )],
        1,
    );

    let (out, way) = import_start_answering(&mut replica, &mut primary, &[]).await;
    assert!(out.ran, "{out:?}");
    assert!(out.retry.is_none(), "{out:?}");
    assert_eq!(out.imported, 1);
    assert_eq!(out.skipped, 2, "the line already set, and the moved head");
    assert!(marker.exists());
    let asked: Vec<u64> = primary
        .caches
        .manual
        .store
        .entries()
        .iter()
        .map(|e| e.number)
        .collect();
    assert_eq!(asked, vec![H2], "the state already there was not touched");
    assert!(way.pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_replica_waits_for_the_primarys_set_before_importing_so_it_cannot_overwrite_a_state() {
    let _fake = Fake::new().await;
    let mut replica = Mini::new(StoreMode::Replica);
    replica.poll().await;
    std::fs::write(replica.dir.path().join("ignore.jsonl"), IGNORE_FILE_TEXT).unwrap();
    let marker = replica.state().join(IMPORT_MARKER_FILE);
    let link = Arc::new(ReplicaLink::default());
    let way = Loopback::new(100, marker.clone());
    let dyn_way: Arc<dyn PrimaryLink> = way.clone();
    link.attach(dyn_way);
    let dir = replica.dir.path().to_path_buf();

    // The primary's set has not arrived.
    let out = import::run_replica(&replica.client, ME, &mut replica.caches, &dir, &link).await;
    assert!(out.waiting && !out.ran && out.imported == 0, "{out:?}");
    assert!(
        way.pending.lock().unwrap().is_empty(),
        "nothing was sent up"
    );
    assert!(!marker.exists());
}

// ══ Q2b-8: what the logs may say ═════════════════════════════════════════════

#[tokio::test]
async fn logs_carry_closed_words_and_counts_never_a_reason_a_title_a_login_or_an_import_line() {
    install_log_capture();
    let fake = Fake::new().await;
    let title = fake
        .world
        .prs
        .iter()
        .find(|p| p["number"] == B)
        .map(|p| p["title"].as_str().unwrap().to_owned())
        .unwrap();
    let ignore = "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"SECRET-SHARED-import\",\"note\":\"SECRET-SHARED-note\"}\n";
    let p = Primary::start(&fake).await;
    let sat = Replica::join(&p, &fake, SAT, Some(ignore)).await;
    let mut work = Crafted::admit(&p.rig, &p.enrol(WORK, Egress::Work), Egress::Work).await;

    // Writes on every path the feature added.
    p.pane(hold(B, "SECRET-SHARED-primary-hold")).await.unwrap();
    sat.queue
        .handle
        .apply(
            defer(A, "SECRET-SHARED-satellite-defer", Some("mallory-9")),
            SetBy::operator("Example Satellite"),
        )
        .await
        .unwrap();
    let _ = sat
        .queue
        .handle
        .apply(
            hold(W1, &"SECRET-SHARED-too-long ".repeat(10)),
            SetBy::perri("focus-7"),
        )
        .await;
    sat.queue.refresh.send(()).unwrap();
    eventually("the import", PATIENT, || p.entry(H1).is_some()).await;
    // Refusals: a work satellite, a network peer, a satellite with a bad actor.
    work.write(
        PerriQueueVerb::Hold,
        B,
        Some("SECRET-SHARED-work-hold"),
        SetBy::operator("kobe"),
    )
    .await;
    work.history(B).await;
    let mut tcp = p.rig.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    tcp.send(&ClientMsg::PerriHiddenWrite {
        request_id: "t1".into(),
        op: PerriQueueVerb::Hold,
        repo: REPO.into(),
        number: B,
        reason: Some("SECRET-SHARED-tcp-hold".into()),
        deferred_to: Some("mallory-9".into()),
        until: None,
        resurface_on_new_head: None,
        until_head_changes: None,
        actor: SetBy::operator("mallory-9"),
    })
    .await;
    tcp.next_matching("the refusal", |m| {
        matches!(m, ServerMsg::PerriHiddenWriteResult { .. })
    })
    .await;
    sat.queue.handle.history(REPO, A).await.unwrap();
    eventually("the set on the satellite", PATIENT, || {
        sat.queue.hidden(A).is_some()
    })
    .await;
    work.barrier().await;

    let logs = captured_logs();
    assert!(logs.contains("nostromo::ipc"), "the capture works");
    for secret in ["SECRET-SHARED", "mallory-9", title.as_str()] {
        assert!(
            !logs.contains(secret),
            "the logs contain {secret:?}:\n{}",
            logs.lines()
                .filter(|l| l.contains(secret))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    // And nothing of it was written to the work satellite.
    assert!(!work.raw().contains("SECRET-SHARED"), "{}", work.raw());
}

// ══ the base: what each mode of the same handle does at the pane ══════════════

#[tokio::test]
async fn a_primary_with_no_satellite_keeps_working_as_it_did() {
    let fake = Fake::new().await;
    let p = Primary::start(&fake).await;
    assert_eq!(p.queue.handle.mode(), StoreMode::Home);
    p.pane(hold(B, "parked")).await.unwrap();
    assert_eq!(p.queue.group(B), Some(QueueGroup::Held));
    p.pane(unhide(B)).await.unwrap();
    assert_eq!(p.queue.group(B), Some(QueueGroup::NeedsYou));
    assert!(
        p.queue.holds_file().exists(),
        "the primary keeps its own file"
    );
}
