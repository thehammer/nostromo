//! The approval wire, end to end (AP0b): a real `Server` on a temp Unix socket and an
//! ephemeral TCP port, a real `SessionManager` running the hermetic fake `claude`
//! (`tests/support/fake_claude_perm.py`), the real `ApprovalBroker` over a temp audit
//! directory, and `Peers` standing in for "what process is behind this socket".
//!
//! Order of the file (contract section 10):
//!   1. a Unix "app" (the verified Mac app, `renders_approvals: true`): the positive controls;
//!   2. a Unix "agent" (`LocalOther`: an agent's own Bash, even one that claims `mac_app`);
//!   3. raw TCP (a LAN peer).
//!
//! What this pins, from outside the daemon:
//! - a request is held for a human only when the guard let it through, the session carries
//!   the guard hook, and a verified app that renders approvals is connected;
//! - only the verified app answers (with its connection's nonce); first answer wins;
//! - what the CLI is told for each ending, byte for byte;
//! - which frames reach whom: a TCP peer learns at most a count, and never for a sensitive focus;
//! - every refusal leaves a `refusal` entry in the audit log.
//!
//! Time is paused tokio time and never advances unless a test calls `tokio::time::advance`.
//! Every wait polls in real time and yields, so the paused clock cannot run ahead on its own
//! while a socket or a child process is slow. Environment variables are process-wide, so every
//! test takes `ENV_LOCK`.

use std::collections::VecDeque;
use std::future::Future;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use nostromo::approvals::audit::{AuditFilter, Entry, Event};
use nostromo::approvals::broker::{
    ApprovalBroker, BrokerParts, APPROVAL_TIMEOUT, APPROVAL_UNAVAILABLE_MESSAGE, NO_APP_MESSAGE,
    PRESENTER_GRACE, TIMED_OUT_MESSAGE,
};
use nostromo::approvals::guard::{
    self, hook_settings_json, PaneInfo, PaneProbe, ProbeError, TmuxSocket, GUARD_MESSAGE,
};
use nostromo::approvals::request::{AskRule, SettingsSource};
use nostromo::approvals::rules::CandidateKind;
use nostromo::approvals::wire::{
    AnswerRefusal, ApprovalDecision, ApprovalOption, ApprovalRequestWire, DecisionKind,
    PersistedRuleWire, QuestionAnswer, RefusalChannel, RuleScopeChoice, RulesQuarantineWire,
    SessionRuleWire,
};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::peer_verify::testing::{app_info, script_info};
use nostromo::ipc::peer_verify::{CodeIdentity, PeerInfo, PeerVerifier, UnverifiedReason};
use nostromo::ipc::protocol::{
    ClientMsg, PermissionDecision, ServerMsg, SessionAction, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::{SessionManager, CLAUDE_BIN_ENV};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::mpsc;

// ── fixtures ──────────────────────────────────────────────────────────────────

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/approvals")
}

fn fixture(name: &str) -> Value {
    let path = fixtures_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// Every topic a client can name.
const ALL_TOPICS: [Topic; 12] = [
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
];

// ── test doubles ──────────────────────────────────────────────────────────────

/// Who is behind each Unix connection, in accept order: the test queues the identity right
/// before it connects. A connection with nothing queued is unidentifiable (never the app).
#[derive(Default)]
struct Peers {
    next: Mutex<VecDeque<PeerInfo>>,
}

impl Peers {
    fn queue(&self, info: PeerInfo) {
        self.next.lock().unwrap().push_back(info);
    }
}

impl PeerVerifier for Peers {
    fn inspect(&self, _fd: BorrowedFd<'_>, verify_code: bool) -> Option<PeerInfo> {
        let mut info = self.next.lock().unwrap().pop_front()?;
        if !verify_code {
            info.code = CodeIdentity::Unverified {
                reason: UnverifiedReason::NotChecked,
            };
        }
        Some(info)
    }

    /// The answer-time look at the peer: the very process accepted at `Hello`.
    fn reinspect(&self, _fd: BorrowedFd<'_>, accepted: &PeerInfo) -> Option<PeerInfo> {
        Some(accepted.clone())
    }
}

/// tmux as the guard sees it: pane `%9` runs a production shell.
struct ProdPane;

impl PaneProbe for ProdPane {
    fn pane(&self, _socket: &TmuxSocket, target: &str) -> Result<Option<PaneInfo>, ProbeError> {
        Ok((target == "%9").then(|| PaneInfo {
            pid: 4242,
            title: "production:portal:web".into(),
        }))
    }

    fn all_panes(&self, _socket: &TmuxSocket) -> Result<Vec<PaneInfo>, ProbeError> {
        Ok(Vec::new())
    }

    fn subtree_args(&self, _pid: u32) -> Result<Vec<String>, ProbeError> {
        Ok(Vec::new())
    }

    fn servers(&self, _extra_dirs: &[PathBuf]) -> Result<Vec<TmuxSocket>, ProbeError> {
        Ok(vec![TmuxSocket::Default])
    }
}

struct NoRules;

impl SettingsSource for NoRules {
    fn ask_rules(&self, _cwd: Option<&Path>) -> Vec<AskRule> {
        Vec::new()
    }
}

// ── the world ─────────────────────────────────────────────────────────────────

struct KillOnDrop(Arc<Mutex<SessionManager>>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown();
    }
}

#[derive(Clone, Copy)]
struct Opts {
    /// Sessions carry the guard hook in their arguments (the production case).
    guard_hook: bool,
}

const GUARDED: Opts = Opts { guard_hook: true };

struct Rig {
    // Declared first so the fake CLIs are killed before their directory goes.
    _kill: KillOnDrop,
    server: Server,
    socket_path: PathBuf,
    tcp_port: u16,
    session_mgr: Arc<Mutex<SessionManager>>,
    broker: ApprovalBroker,
    peers: Arc<Peers>,
    tmp: TempDir,
    spawns: usize,
    sentinels: usize,
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Run `body` in a fresh world on a paused-clock runtime. Serialized: the environment is process-wide.
fn run<Fut: Future<Output = ()>>(opts: Opts, body: impl FnOnce(Rig) -> Fut) {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(async move {
        let rig = Rig::new(opts).await;
        body(rig).await;
    });
}

impl Rig {
    async fn new(opts: Opts) -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let approvals_dir = tmp.path().join("approvals");
        std::env::set_var("HOME", &home);
        std::env::set_var(nostromo::approvals::APPROVALS_DIR_ENV, &approvals_dir);
        std::env::set_var(guard::GUARD_BIN_ENV, env!("CARGO_BIN_EXE_nostromo-guard"));

        let broker = ApprovalBroker::new(
            nostromo::approvals::audit::AuditLog::open(&approvals_dir).unwrap(),
            BrokerParts {
                probe: Arc::new(|| Box::new(ProdPane)),
                settings: Arc::new(NoRules),
                ..BrokerParts::system()
            },
        );
        // A loaded test machine must not look like a hung mount (the production budget is 500 ms).
        broker.set_rule_timeout_for_test(Duration::from_secs(60));
        let mut mgr = SessionManager::with_store_path(tmp.path().join("daemon-sessions.json"));
        mgr.configure_approvals(broker.clone());
        if !opts.guard_hook {
            mgr.omit_guard_hook_for_test();
        }
        let session_mgr = Arc::new(Mutex::new(mgr));
        let peers = Arc::new(Peers::default());
        let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
        let socket_path = tmp.path().join("test.sock");
        let server = Server::bind(
            &socket_path,
            Arc::clone(&session_mgr),
            tmp.path().join("perri-state"),
            Arc::clone(&decisions),
            peers.clone(),
            false,
            nostromo::terminal::TerminalManager::in_memory(),
        )
        .expect("bind the unix socket");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
        let tcp_port = listener.local_addr().unwrap().port();
        server.bind_tcp(
            listener,
            Arc::clone(&session_mgr),
            tmp.path().join("perri-state"),
            decisions,
        );
        Self {
            _kill: KillOnDrop(Arc::clone(&session_mgr)),
            server,
            socket_path,
            tcp_port,
            session_mgr,
            broker,
            peers,
            tmp,
            spawns: 0,
            sentinels: 0,
        }
    }

    /// Start a session of the fake CLI under `tag`.
    fn spawn(&mut self, tag: &str) -> Fake {
        self.spawns += 1;
        let dir = self.tmp.path().join(format!("fake-{}", self.spawns));
        std::fs::create_dir_all(&dir).unwrap();
        let wrapper = dir.join("claude");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
                dir.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var(CLAUDE_BIN_ENV, &wrapper);
        let work = self.tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let sid = self
            .session_mgr
            .lock()
            .unwrap()
            .spawn_session(
                tag.into(),
                "cody".into(),
                format!("view-{tag}"),
                Some(work.clone()),
                None,
                false,
            )
            .expect("the session starts")
            .unwrap_or_default();
        Fake { dir, work, sid }
    }

    fn say(&self, tag: &str, text: &str) {
        self.session_mgr
            .lock()
            .unwrap()
            .send_user_message(tag, text, &[])
            .expect("the message is accepted");
    }

    /// Spawn `tag`, say `cue`, and wait for the request to be shown to `app`.
    async fn held(&mut self, app: &mut Conn, tag: &str, cue: &str) -> (Fake, ApprovalRequestWire) {
        let fake = self.spawn(tag);
        self.say(tag, cue);
        let wire = app.next_request().await;
        (fake, wire)
    }

    /// Broadcast a frame nobody cares about. The broadcast channel is ordered, so a client that has
    /// received it has received every broadcast sent before it.
    fn sentinel(&mut self) -> String {
        self.sentinels += 1;
        let message = format!("sentinel-{}", self.sentinels);
        let _ = self.server.tx.send(ServerMsg::Error {
            message: message.clone(),
        });
        message
    }

    fn audit(&self) -> Vec<Entry> {
        self.broker
            .audit()
            .read(everything(), &AuditFilter::default())
            .unwrap()
    }

    fn refusals(&self) -> Vec<Entry> {
        self.audit()
            .into_iter()
            .filter(|e| matches!(e.event, Event::Refusal { .. }))
            .collect()
    }

    fn outcomes(&self) -> Vec<Entry> {
        self.audit()
            .into_iter()
            .filter(|e| matches!(e.event, Event::Outcome { .. }))
            .collect()
    }

    async fn wait_refusals(&self, n: usize) -> Vec<Entry> {
        wait_until(&format!("{n} refusal entries"), || {
            let r = self.refusals();
            (r.len() >= n).then_some(r)
        })
        .await
    }

    async fn wait_outcome(&self, tool_use_id: &str) -> Entry {
        wait_until(&format!("an outcome for {tool_use_id}"), || {
            self.outcomes()
                .into_iter()
                .find(|e| e.tool_use_id.as_deref() == Some(tool_use_id))
        })
        .await
    }

    // ── connections ──

    /// The verified Mac app. `renders`: whether it subscribes with `renders_approvals`.
    async fn app(&self, renders: bool) -> Conn {
        self.open_unix(
            app_info(),
            Some("mac_app"),
            serde_json::to_value(ClientMsg::Subscribe {
                topics: vec![Topic::Decision],
                renders_decisions: false,
                renders_approvals: renders,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            })
            .unwrap(),
        )
        .await
    }

    /// The verified Mac app, subscribing with a hand-written frame.
    async fn app_subscribing(&self, subscribe: Value) -> Conn {
        self.open_unix(app_info(), Some("mac_app"), subscribe).await
    }

    /// An agent's own process on the daemon's socket. It claims to be the Mac app and claims to
    /// render approvals; the process behind it is not the app.
    async fn agent(&self, topics: Vec<Topic>) -> Conn {
        self.open_unix(
            script_info(),
            Some("mac_app"),
            serde_json::to_value(ClientMsg::Subscribe {
                topics,
                renders_decisions: false,
                renders_approvals: true,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            })
            .unwrap(),
        )
        .await
    }

    /// A LAN peer, which claims to render approvals too.
    async fn tcp(&self, topics: Vec<Topic>) -> Conn {
        let s = TcpStream::connect(("127.0.0.1", self.tcp_port))
            .await
            .expect("tcp connect");
        let (r, w) = s.into_split();
        Conn::start(r, w)
            .handshake(
                None,
                serde_json::to_value(ClientMsg::Subscribe {
                    topics,
                    renders_decisions: false,
                    renders_approvals: true,
                    capabilities: vec![],
                    operator_nonce: None,
                    resume: Default::default(),
                    seq_epoch: None,
                })
                .unwrap(),
            )
            .await
    }

    async fn open_unix(&self, info: PeerInfo, client_kind: Option<&str>, subscribe: Value) -> Conn {
        self.peers.queue(info);
        let s = UnixStream::connect(&self.socket_path)
            .await
            .expect("unix connect");
        let (r, w) = s.into_split();
        Conn::start(r, w).handshake(client_kind, subscribe).await
    }
}

fn everything() -> std::ops::Range<DateTime<Utc>> {
    Utc::now() - ChronoDuration::days(2)..Utc::now() + ChronoDuration::days(2)
}

/// Real-time polling that never parks the (paused) runtime, so the clock stays where the test put it.
async fn wait_until<R>(what: &str, mut ready: impl FnMut() -> Option<R>) -> R {
    let start = Instant::now();
    loop {
        if let Some(v) = ready() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out (real time) waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
}

/// Give spawned tasks, sockets and the blocking pool a moment of real time, without parking the runtime.
async fn settle() {
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
}

// ── a client connection ───────────────────────────────────────────────────────

/// One connection, read by a task of its own: frames are collected as they arrive and examined
/// by polling, so a wait never parks the paused runtime.
struct Conn {
    tx: Box<dyn AsyncWrite + Unpin + Send>,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    raw: Vec<Vec<u8>>,
    seen: Vec<ServerMsg>,
    cursor: usize,
    nonce: Option<String>,
    features: Vec<String>,
    connect_frames: Vec<ServerMsg>,
    /// How many frames of each kind `nth` has handed out.
    taken: std::collections::HashMap<&'static str, usize>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Conn {
    fn start<R, W>(mut r: R, w: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Ok(bytes) = read_frame(&mut r).await {
                if tx.send(bytes).is_err() {
                    break;
                }
            }
        });
        Self {
            tx: Box::new(w),
            rx,
            raw: Vec::new(),
            seen: Vec::new(),
            cursor: 0,
            nonce: None,
            features: Vec::new(),
            connect_frames: Vec::new(),
            taken: std::collections::HashMap::new(),
            reader,
        }
    }

    /// Hello, Welcome, Subscribe, then a Ping/Pong so the subscription is registered.
    async fn handshake(mut self, client_kind: Option<&str>, subscribe: Value) -> Self {
        self.send(&ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "approvals-wire-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: client_kind.map(str::to_owned),
            client_build: None,
            role: None,
        })
        .await;
        match self
            .next("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await
        {
            ServerMsg::Welcome {
                operator_nonce,
                features,
                ..
            } => {
                self.nonce = operator_nonce;
                self.features = features;
            }
            _ => unreachable!(),
        }
        self.send_raw(&serde_json::to_vec(&subscribe).unwrap())
            .await;
        self.connect_frames = self.sync().await;
        self
    }

    async fn send(&mut self, msg: &ClientMsg) {
        self.send_raw(&serde_json::to_vec(msg).unwrap()).await;
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        write_frame(&mut self.tx, bytes)
            .await
            .expect("write a frame");
    }

    /// Move whatever has arrived into `seen`.
    fn pump(&mut self) {
        while let Ok(bytes) = self.rx.try_recv() {
            let msg: ServerMsg = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                panic!(
                    "undecodable frame ({e}): {}",
                    String::from_utf8_lossy(&bytes)
                )
            });
            self.raw.push(bytes);
            self.seen.push(msg);
        }
    }

    fn find_from_cursor(&mut self, pred: &impl Fn(&ServerMsg) -> bool) -> Option<usize> {
        self.pump();
        (self.cursor..self.seen.len()).find(|&i| pred(&self.seen[i]))
    }

    /// The next frame (from where the last `next`/`sync` stopped) that `pred` accepts.
    async fn next(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        let start = Instant::now();
        loop {
            if let Some(i) = self.find_from_cursor(&pred) {
                self.cursor = i + 1;
                return self.seen[i].clone();
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out (real time) waiting for {what}; got {:#?}",
                self.seen
            );
            std::thread::sleep(Duration::from_millis(2));
            tokio::task::yield_now().await;
        }
    }

    /// The next frame of a kind that has not been handed out yet, wherever it falls among the
    /// other frames (frames of different kinds can arrive in either order).
    async fn nth(&mut self, kind: &'static str, pred: fn(&ServerMsg) -> bool) -> ServerMsg {
        let n = self.taken.get(kind).copied().unwrap_or(0);
        let start = Instant::now();
        loop {
            self.pump();
            if let Some(m) = self.seen.iter().filter(|m| pred(m)).nth(n) {
                let m = m.clone();
                self.taken.insert(kind, n + 1);
                return m;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out (real time) waiting for {kind} #{}; got {:#?}",
                n + 1,
                self.seen
            );
            std::thread::sleep(Duration::from_millis(2));
            tokio::task::yield_now().await;
        }
    }

    async fn next_request(&mut self) -> ApprovalRequestWire {
        match self.nth("approval_request", is_request).await {
            ServerMsg::ApprovalRequest { tag, request } => {
                assert_eq!(
                    tag, request.tag,
                    "the frame and the request name the same focus"
                );
                request
            }
            _ => unreachable!(),
        }
    }

    async fn next_resolved(&mut self) -> (String, String, Option<String>) {
        match self.nth("approval_resolved", is_resolved).await {
            ServerMsg::ApprovalResolved {
                request_id,
                outcome,
                by_window,
                ..
            } => (request_id, outcome, by_window),
            _ => unreachable!(),
        }
    }

    async fn next_refused(&mut self) -> (String, AnswerRefusal, Option<String>) {
        match self.nth("approval_answer_refused", is_answer_refused).await {
            ServerMsg::ApprovalAnswerRefused {
                request_id,
                code,
                outcome,
                ..
            } => (request_id, code, outcome),
            _ => unreachable!(),
        }
    }

    /// Ping, wait for the Pong; the frames that came before it (from the cursor), Pong excluded.
    async fn sync(&mut self) -> Vec<ServerMsg> {
        let start = self.cursor;
        self.send(&ClientMsg::Ping).await;
        self.next("the Pong", |m| matches!(m, ServerMsg::Pong))
            .await;
        self.seen[start..self.cursor - 1].to_vec()
    }

    /// Wait until some frame received so far, or yet to come, satisfies `pred`; does not move the
    /// cursor (for frames that may have been passed over by a later `next`).
    async fn wait_seen(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) {
        let start = Instant::now();
        loop {
            if self.all().iter().any(&pred) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out (real time) waiting for {what}; got {:#?}",
                self.seen
            );
            std::thread::sleep(Duration::from_millis(2));
            tokio::task::yield_now().await;
        }
    }

    async fn wait_pending(&mut self, tag: &str, count: u32) {
        let want = tag.to_owned();
        self.wait_seen(&format!("pending {count} for {tag}"), move |m| {
            matches!(m, ServerMsg::ApprovalPending { tag, count: c, .. } if *tag == want && *c == count)
        })
        .await;
    }

    /// The `approval_request` frame for `request_id`, as it was received (JSON).
    fn request_frame(&mut self, request_id: &str) -> Value {
        self.pump();
        self.raw
            .iter()
            .filter_map(|b| serde_json::from_slice::<Value>(b).ok())
            .find(|v| v["type"] == "approval_request" && v["request"]["request_id"] == request_id)
            .expect("an approval_request frame")
    }

    /// Wait until the broadcast `sentinel` has arrived (everything sent before it has too).
    async fn through(&mut self, sentinel: &str) {
        let want = sentinel.to_owned();
        self.next(
            "the sentinel",
            move |m| matches!(m, ServerMsg::Error { message } if *message == want),
        )
        .await;
    }

    /// Everything this connection has received so far.
    fn all(&mut self) -> &[ServerMsg] {
        self.pump();
        &self.seen
    }

    fn saw(&mut self, pred: impl Fn(&ServerMsg) -> bool) -> bool {
        self.all().iter().any(pred)
    }

    fn snapshot_on_connect(&self) -> Option<Vec<ApprovalRequestWire>> {
        self.connect_frames.iter().find_map(|m| match m {
            ServerMsg::ApprovalsSnapshot { requests } => Some(requests.clone()),
            _ => None,
        })
    }

    /// The `approval_answer` this connection sends (echoing its own nonce).
    async fn answer(&mut self, request_id: &str, decision: ApprovalDecision, window: &str) {
        let msg = approval_answer(request_id, decision, window, self.nonce.as_deref());
        self.send(&msg).await;
    }

    async fn allow(&mut self, request_id: &str, window: &str) {
        self.answer(request_id, allow_once(), window).await;
    }

    async fn deny(&mut self, request_id: &str, window: &str) {
        self.answer(request_id, deny(None), window).await;
    }
}

fn approval_answer(
    request_id: &str,
    decision: ApprovalDecision,
    window: &str,
    nonce: Option<&str>,
) -> ClientMsg {
    ClientMsg::ApprovalAnswer {
        request_id: request_id.into(),
        decision,
        window_id: window.into(),
        operator_nonce: nonce.map(str::to_owned),
    }
}

fn allow_once() -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::AllowOnce,
        note: None,
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

fn deny(note: Option<&str>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::Deny,
        note: note.map(str::to_owned),
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

fn deny_and_stop(note: Option<&str>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::DenyAndStop,
        note: note.map(str::to_owned),
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

// ── predicates over frames ────────────────────────────────────────────────────

fn is_request(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalRequest { .. })
}

fn is_snapshot(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalsSnapshot { .. })
}

fn is_resolved(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalResolved { .. })
}

fn is_guard_blocked(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalGuardBlocked { .. })
}

fn is_answer_refused(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalAnswerRefused { .. })
}

fn is_pending(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalPending { .. })
}

fn is_secure_connection_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
}

/// Frames that carry (or can carry) what an agent asked to run: never for a TCP peer.
fn carries_content(m: &ServerMsg) -> bool {
    is_request(m)
        || is_snapshot(m)
        || is_resolved(m)
        || is_guard_blocked(m)
        || is_answer_refused(m)
        || matches!(m, ServerMsg::SessionPermissionRequest { .. })
}

fn pending_counts(frames: &[ServerMsg], tag: &str) -> Vec<u32> {
    frames
        .iter()
        .filter_map(|m| match m {
            ServerMsg::ApprovalPending { tag: t, count, .. } if t == tag => Some(*count),
            _ => None,
        })
        .collect()
}

// ── what the fake CLI saw ─────────────────────────────────────────────────────

struct Fake {
    dir: PathBuf,
    work: PathBuf,
    /// The Claude session id the spawn was given.
    sid: String,
}

impl Fake {
    fn read_lines(&self, file: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join(file))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{file}: {e}: {l}")))
            .collect()
    }

    /// Every answer the fake received, as `{request_id, tool_use_id, response: <frame>}`.
    fn responses(&self) -> Vec<Value> {
        self.read_lines("responses.jsonl")
    }

    /// Every line the daemon wrote to the fake's stdin.
    fn stdin(&self) -> Vec<Value> {
        self.read_lines("stdin.jsonl")
    }

    fn raw_stdin(&self) -> String {
        std::fs::read_to_string(self.dir.join("stdin.jsonl")).unwrap_or_default()
    }

    async fn wait_responses(&self, n: usize) -> Vec<Value> {
        wait_until(&format!("{n} answer(s) to reach the fake"), || {
            let r = self.responses();
            (r.len() >= n).then_some(r)
        })
        .await
    }

    /// The only thing the daemon ever wrote to the CLI is the user's own message(s).
    #[track_caller]
    fn assert_no_control_responses(&self) {
        let stdin = self.stdin();
        assert!(
            stdin.iter().all(|f| f["type"] == "user"),
            "nothing but user messages may have been written to the CLI: {stdin:?}"
        );
        assert!(self.responses().is_empty(), "{:?}", self.responses());
    }

    /// T-AP0b-3: nothing the daemon wrote to the CLI is an allow.
    #[track_caller]
    fn assert_never_allowed(&self) {
        let raw = self.raw_stdin();
        assert!(
            !raw.contains("\"behavior\":\"allow\"") && !raw.contains("\"behavior\": \"allow\""),
            "{raw}"
        );
        for line in self.responses() {
            let body = &line["response"]["response"]["response"];
            assert_ne!(body["behavior"], "allow", "{line}");
            assert!(body.get("updatedInput").is_none(), "{line}");
        }
    }
}

/// The frame the CLI receives to be told no, with `message`.
fn deny_frame(cli_request_id: &str, message: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": cli_request_id,
            "response": { "behavior": "deny", "message": message }
        }
    })
}

fn cli_request_id(line: &Value) -> &str {
    line["request_id"]
        .as_str()
        .expect("the fake records which request an answer was for")
}

fn entry_peer(e: &Entry) -> Value {
    match &e.event {
        Event::Refusal { peer, .. } => peer.clone().expect("a refusal names the peer"),
        other => panic!("not a refusal: {other:?}"),
    }
}

fn refusal_code(e: &Entry) -> &str {
    match &e.event {
        Event::Refusal { refusal_code, .. } => refusal_code,
        other => panic!("not a refusal: {other:?}"),
    }
}

fn outcome_name(e: &Entry) -> &str {
    match &e.event {
        Event::Outcome { outcome, .. } => outcome,
        other => panic!("not an outcome: {other:?}"),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. The verified Mac app (renders_approvals: true): the positive controls
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn protocol_version_is_unchanged_at_4() {
    assert_eq!(
        PROTOCOL_VERSION, 4,
        "approvals are additive: an old Mac keeps working"
    );
}

#[test]
fn welcome_announces_approvals_v1_to_every_kind_of_peer_and_a_nonce_only_to_the_app() {
    run(GUARDED, |rig| async move {
        let app = rig.app(true).await;
        let agent = rig.agent(vec![]).await;
        let tcp = rig.tcp(vec![]).await;

        for (who, conn) in [("app", &app), ("agent", &agent), ("tcp", &tcp)] {
            assert!(
                conn.features.iter().any(|f| f == "approvals_v1"),
                "{who}: {:?}",
                conn.features
            );
        }
        assert!(
            app.nonce.is_some(),
            "the verified app's Welcome carries the nonce its answers must echo"
        );
        assert!(agent.nonce.is_none() && tcp.nonce.is_none());
    });
}

#[test]
fn a_request_from_a_guarded_session_is_held_and_shown_to_the_app_with_a_pending_count() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        assert_eq!(
            app.snapshot_on_connect(),
            Some(vec![]),
            "a new presenter is sent a snapshot: nothing held yet"
        );

        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        assert_eq!(wire.tag, "cody-1");
        assert_eq!(wire.tool_use_id, "toolu_simple_rm_0");
        assert_eq!(wire.tool_name, "Bash");
        assert_eq!(
            wire.input,
            fixture("simple_rm")["requests"][0]["request"]["input"]
        );
        assert_eq!(wire.cwd.as_deref(), Some(fake.work.to_str().unwrap()));
        assert_eq!(wire.deadline_at_ms - wire.created_at_ms, 15 * 60 * 1000);
        app.wait_pending("cody-1", 1).await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot(), vec![wire], "the broker holds it");
    });
}

#[test]
fn a_presenter_that_connects_later_is_sent_the_held_requests_in_its_snapshot() {
    run(GUARDED, |mut rig| async move {
        let mut first = rig.app(true).await;
        let (_fake, wire) = rig.held(&mut first, "cody-1", "FIXTURE:simple_rm").await;

        let second = rig.app(true).await;

        assert_eq!(second.snapshot_on_connect(), Some(vec![wire]));
    });
}

#[test]
fn a_connection_that_resubscribes_with_renders_approvals_becomes_a_presenter() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(false).await;
        // Not rendering yet: the request is denied at once.
        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        fake.wait_responses(1).await;
        assert!(!app.saw(is_request));

        app.send(&ClientMsg::Subscribe {
            topics: vec![Topic::Decision],
            renders_decisions: false,
            renders_approvals: true,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .await;
        let snapshot = app.next("the snapshot", is_snapshot).await;
        assert!(
            matches!(snapshot, ServerMsg::ApprovalsSnapshot { ref requests } if requests.is_empty())
        );
        rig.say("cody-1", "FIXTURE:cancel");

        let wire = app.next_request().await;
        assert_eq!(wire.tool_use_id, "toolu_cancel_0");
        assert!(rig.broker.has_approval_presenter());
    });
}

#[test]
fn the_agent_is_told_exactly_what_the_human_decided() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let fake = rig.spawn("cody-1");
        let input = fixture("simple_rm")["requests"][0]["request"]["input"].clone();
        // (decision, window, the body the CLI must receive, the outcome the log must record)
        let long_note = "n".repeat(600);
        let cases: Vec<(ApprovalDecision, &str, Value, &str)> = vec![
            (
                allow_once(),
                "win-allow",
                json!({ "behavior": "allow", "updatedInput": input }),
                "allowed_once",
            ),
            (
                deny(None),
                "win-deny",
                json!({ "behavior": "deny", "message": "The user denied this in Nostromo." }),
                "denied",
            ),
            (
                deny(Some("use /tmp/y instead")),
                "win-note",
                json!({ "behavior": "deny", "message": "The user denied this in Nostromo.\n\nUser's note: use /tmp/y instead" }),
                "denied",
            ),
            (
                deny(Some("a\u{200B}b\u{202E}c\nd")),
                "win-clean",
                json!({ "behavior": "deny", "message": "The user denied this in Nostromo.\n\nUser's note: abc d" }),
                "denied",
            ),
            (
                deny(Some(&long_note)),
                "win-long",
                json!({ "behavior": "deny", "message": format!("The user denied this in Nostromo.\n\nUser's note: {}", "n".repeat(500)) }),
                "denied",
            ),
            (
                deny_and_stop(None),
                "win-stop",
                json!({ "behavior": "deny", "message": "The user denied this in Nostromo.", "interrupt": true }),
                "denied_and_stopped",
            ),
            (
                deny_and_stop(Some("stop it")),
                "win-stop-note",
                json!({ "behavior": "deny", "message": "The user denied this in Nostromo.\n\nUser's note: stop it", "interrupt": true }),
                "denied_and_stopped",
            ),
        ];

        for (i, (decision, window, body, outcome)) in cases.into_iter().enumerate() {
            rig.say("cody-1", "FIXTURE:simple_rm");
            let wire = app.next_request().await;

            app.answer(&wire.request_id, decision, window).await;

            let responses = fake.wait_responses(i + 1).await;
            let line = &responses[i];
            assert_eq!(
                line["response"],
                json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": cli_request_id(line), "response": body }
                }),
                "{window}: the frame the CLI receives, in the control_response wrapper"
            );
            assert_eq!(
                app.next_resolved().await,
                (
                    wire.request_id.clone(),
                    outcome.to_owned(),
                    Some(window.to_owned())
                )
            );
            let logged = wait_until("the outcome entry", || {
                rig.outcomes()
                    .into_iter()
                    .find(|e| e.request_id.as_deref() == Some(wire.request_id.as_str()))
            })
            .await;
            let Event::Outcome {
                outcome: name,
                by_window,
                latency_ms,
                ..
            } = &logged.event
            else {
                unreachable!()
            };
            assert_eq!(
                (name.as_str(), by_window.as_deref()),
                (outcome, Some(window))
            );
            assert!(
                latency_ms.is_some(),
                "{window}: the log records how long the human took"
            );
        }
    });
}

#[test]
fn allow_once_sends_back_the_input_exactly_as_the_cli_sent_it_even_when_it_is_odd() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let fake = rig.spawn("cody-1");
        let mut expected = Vec::new();
        for name in ["bidi", "cyrillic", "zero_width", "all_fields", "edit"] {
            expected.push(fixture(name)["requests"][0]["request"]["input"].clone());
            rig.say("cody-1", &format!("FIXTURE:{name}"));
            let wire = app.next_request().await;
            app.allow(&wire.request_id, "w").await;
            fake.wait_responses(expected.len()).await;
        }

        let responses = fake.responses();
        for (line, input) in responses.iter().zip(&expected) {
            assert_eq!(
                line["response"]["response"]["response"],
                json!({ "behavior": "allow", "updatedInput": input }),
                "the input goes back unchanged"
            );
        }
    });
}

/// T-AP0b-2: what the card is shown is the CLI's input, as a JSON value, for every fixture.
#[test]
fn the_held_requests_input_equals_the_clis_input_for_every_fixture() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let fake = rig.spawn("cody-1");
        let mut names: Vec<String> = std::fs::read_dir(fixtures_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
            // Not a held can_use_tool request: a request with no tool_use_id and a string input
            // (unreadable), another control_request subtype, and the guard's fixtures (denied).
            .filter(|n| n != "malformed" && n != "non_can_use_tool" && !n.starts_with("guard_"))
            .collect();
        names.sort();
        assert!(names.len() >= 20, "the fixture set is found: {names:?}");

        let mut answered = 0;
        for name in &names {
            let requests: Vec<Value> = fixture(name)["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["request"].clone())
                .collect();
            for r in &requests {
                assert_eq!(
                    r["subtype"], "can_use_tool",
                    "{name} is a can_use_tool fixture"
                );
            }
            rig.say("cody-1", &format!("FIXTURE:{name}"));
            for _ in &requests {
                let wire = app.next_request().await;
                let sent = requests
                    .iter()
                    .find(|r| r["tool_use_id"] == wire.tool_use_id.as_str())
                    .unwrap_or_else(|| {
                        panic!(
                            "{name}: a request for an unknown tool use {}",
                            wire.tool_use_id
                        )
                    });
                assert_eq!(
                    wire.input, sent["input"],
                    "{name}: the card must show exactly what the CLI asked for (tool use {})",
                    wire.tool_use_id
                );
                // And as it went over the wire, not only in memory.
                let on_wire = app.request_frame(&wire.request_id);
                assert_eq!(on_wire["request"]["input"], sent["input"], "{name}");
                app.deny(&wire.request_id, "w").await;
                answered += 1;
            }
            fake.wait_responses(answered).await;
        }
        fake.assert_never_allowed();
    });
}

#[test]
fn two_windows_answer_one_request_and_only_the_first_reaches_the_agent() {
    run(GUARDED, |mut rig| async move {
        let mut a = rig.app(true).await;
        let mut b = rig.app(true).await;
        let (fake, wire) = rig.held(&mut a, "cody-1", "FIXTURE:simple_rm").await;
        assert_eq!(
            b.next_request().await.request_id,
            wire.request_id,
            "both windows are shown it"
        );
        let before = tokio::time::Instant::now();

        a.allow(&wire.request_id, "win-a").await;
        fake.wait_responses(1).await;
        b.deny(&wire.request_id, "win-b").await;

        let (id, code, outcome) = b.next_refused().await;
        assert_eq!(
            (id.as_str(), code, outcome.as_deref()),
            (
                wire.request_id.as_str(),
                AnswerRefusal::AlreadyResolved,
                Some("allowed_once")
            )
        );
        for window in [&mut a, &mut b] {
            assert_eq!(
                window.next_resolved().await,
                (
                    wire.request_id.clone(),
                    "allowed_once".to_owned(),
                    Some("win-a".to_owned())
                ),
                "every window is told, and who answered"
            );
        }
        settle().await;
        let responses = fake.responses();
        assert_eq!(
            responses.len(),
            1,
            "the CLI receives exactly one response: {responses:?}"
        );
        assert_eq!(
            responses[0]["response"]["response"]["response"]["behavior"],
            "allow"
        );
        assert_eq!(
            tokio::time::Instant::now(),
            before,
            "no clock advance was needed"
        );
        assert!(!a.saw(is_answer_refused), "the winner is not refused");
    });
}

#[test]
fn two_windows_answering_at_the_same_moment_still_produce_exactly_one_response() {
    run(GUARDED, |mut rig| async move {
        let mut a = rig.app(true).await;
        let mut b = rig.app(true).await;
        let (fake, wire) = rig.held(&mut a, "cody-1", "FIXTURE:simple_rm").await;
        b.next_request().await;

        a.allow(&wire.request_id, "win-a").await;
        b.deny(&wire.request_id, "win-b").await;

        let (_, outcome_a, by_a) = a.next_resolved().await;
        let (_, outcome_b, by_b) = b.next_resolved().await;
        assert_eq!(
            (&outcome_a, &by_a),
            (&outcome_b, &by_b),
            "both windows hear the same verdict"
        );
        fake.wait_responses(1).await;
        settle().await;
        let responses = fake.responses();
        assert_eq!(responses.len(), 1, "{responses:?}");
        let behavior = responses[0]["response"]["response"]["response"]["behavior"].clone();
        let (winner, loser) = if by_a.as_deref() == Some("win-a") {
            (&mut a, &mut b)
        } else {
            (&mut b, &mut a)
        };
        assert_eq!(
            behavior,
            if outcome_a == "allowed_once" {
                "allow"
            } else {
                "deny"
            }
        );
        let (_, code, told) = loser.next_refused().await;
        assert_eq!(
            (code, told.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some(outcome_a.as_str()))
        );
        assert!(!winner.saw(is_answer_refused));
    });
}

#[test]
fn an_unanswered_request_is_denied_at_fifteen_minutes_not_at_fourteen_fifty_nine() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        settle().await;

        tokio::time::advance(Duration::from_secs(14 * 60 + 59)).await;
        settle().await;
        fake.assert_no_control_responses();
        assert!(!app.saw(is_resolved), "nothing at 14:59");

        tokio::time::advance(Duration::from_secs(1)).await;
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), TIMED_OUT_MESSAGE)
        );
        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "timed_out".to_owned(), None)
        );
        let outcome = rig.wait_outcome("toolu_simple_rm_0").await;
        assert_eq!(outcome_name(&outcome), "timed_out");

        // A late answer is told what happened, and changes nothing.
        app.allow(&wire.request_id, "late").await;
        let (id, code, told) = app.next_refused().await;
        assert_eq!(
            (id.as_str(), code, told.as_deref()),
            (
                wire.request_id.as_str(),
                AnswerRefusal::AlreadyResolved,
                Some("timed_out")
            )
        );
        settle().await;
        assert_eq!(
            fake.responses().len(),
            1,
            "the late allow produced no second response"
        );
        fake.assert_never_allowed();
    });
}

#[test]
fn when_the_app_disconnects_its_pending_request_is_denied_no_app_after_the_grace_and_not_before() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, _wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        settle().await;

        drop(app);
        wait_until("the daemon to notice the app is gone", || {
            (!rig.broker.has_approval_presenter()).then_some(())
        })
        .await;
        settle().await;
        tokio::time::advance(Duration::from_millis(2900)).await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(
            rig.broker.snapshot().len(),
            1,
            "still pending inside the 3 s grace"
        );

        tokio::time::advance(Duration::from_millis(200)).await;
        let responses = fake.wait_responses(1).await;

        assert!(PRESENTER_GRACE < Duration::from_secs(5));
        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), NO_APP_MESSAGE)
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "no_app"
        );
        fake.assert_never_allowed();
    });
}

#[test]
fn an_app_that_reconnects_within_three_seconds_keeps_the_request_pending_and_gets_it_in_its_snapshot(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        settle().await;
        drop(app);
        wait_until("the daemon to notice the app is gone", || {
            (!rig.broker.has_approval_presenter()).then_some(())
        })
        .await;
        settle().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        settle().await;

        let mut again = rig.app(true).await;

        assert_eq!(
            again.snapshot_on_connect(),
            Some(vec![wire.clone()]),
            "the snapshot redelivers the pending request"
        );
        tokio::time::advance(Duration::from_secs(10)).await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1, "the reconnect kept it");
        again.allow(&wire.request_id, "win-2").await;
        let responses = fake.wait_responses(1).await;
        assert_eq!(
            responses[0]["response"]["response"]["response"]["behavior"],
            "allow"
        );
    });
}

#[test]
fn with_no_app_connected_a_new_request_is_denied_no_app_at_once_whatever_else_is_connected() {
    run(GUARDED, |mut rig| async move {
        // Everything but the app: an agent that claims to be it, and a LAN peer.
        let mut agent = rig.agent(vec![]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let before = tokio::time::Instant::now();

        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), NO_APP_MESSAGE)
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "no_app"
        );
        assert_eq!(
            tokio::time::Instant::now(),
            before,
            "denied at once: no clock advance"
        );
        assert!(rig.broker.snapshot().is_empty());
        let s = rig.sentinel();
        agent.through(&s).await;
        tcp.through(&s).await;
        assert!(!agent.saw(carries_content) && !tcp.saw(carries_content));
        fake.assert_never_allowed();
    });
}

#[test]
fn an_app_that_does_not_render_approvals_is_told_approval_unavailable_at_once_and_nothing_is_held()
{
    // The real Mac app today: verified, connected, `renders_approvals: false`.
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(false).await;
        let before = tokio::time::Instant::now();

        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), APPROVAL_UNAVAILABLE_MESSAGE)
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "approval_unavailable"
        );
        assert_eq!(tokio::time::Instant::now(), before, "no clock advance");
        assert!(rig.broker.snapshot().is_empty(), "nothing held");
        let s = rig.sentinel();
        app.through(&s).await;
        assert!(
            !app.saw(is_request) && !app.saw(is_pending) && !app.saw(is_snapshot),
            "{:?}",
            app.all()
        );
        fake.assert_never_allowed();
    });
}

#[test]
fn a_verified_app_that_omits_the_renders_approvals_key_is_never_a_presenter() {
    // An old Mac: its Subscribe has no `renders_approvals` at all.
    run(GUARDED, |mut rig| async move {
        let mut old_mac = rig
            .app_subscribing(json!({ "type": "subscribe", "topics": ["decision"] }))
            .await;
        assert!(!rig.broker.has_approval_presenter());
        assert_eq!(
            old_mac.snapshot_on_connect(),
            None,
            "no snapshot for a connection that never claimed to render approvals"
        );

        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), APPROVAL_UNAVAILABLE_MESSAGE)
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "approval_unavailable"
        );
        let s = rig.sentinel();
        old_mac.through(&s).await;
        assert!(
            !old_mac.saw(is_request),
            "an old Mac is never shown a card it cannot answer"
        );
    });
}

#[test]
fn stopping_a_session_with_a_held_request_cancels_it_and_nothing_more_is_written_to_the_cli() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        app.wait_pending("cody-1", 1).await;

        app.send(&ClientMsg::SessionControl {
            tag: "cody-1".into(),
            action: SessionAction::Stop,
        })
        .await;

        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "cancelled".to_owned(), None)
        );
        app.wait_pending("cody-1", 0).await;
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "cancelled"
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(
            fake.stdin().len(),
            1,
            "the user's message is the only thing the CLI was ever sent"
        );
        assert!(rig.broker.snapshot().is_empty());
    });
}

#[test]
fn a_new_session_clear_context_with_a_held_request_cancels_it_and_nothing_more_is_written_to_the_cli(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        app.send(&ClientMsg::SessionControl {
            tag: "cody-1".into(),
            action: SessionAction::NewSession,
        })
        .await;

        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "cancelled".to_owned(), None)
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "cancelled"
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(fake.stdin().len(), 1);
        // The cards are gone: a late answer is told so.
        app.allow(&wire.request_id, "late").await;
        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("cancelled"))
        );
    });
}

#[test]
fn a_held_request_the_cli_withdraws_is_resolved_withdrawn_and_nothing_is_written_for_it() {
    // Interrupting the agent makes the CLI withdraw its pending request (spike F6): the card must go.
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        app.wait_pending("cody-1", 1).await;

        app.send(&ClientMsg::SessionInterrupt {
            tag: "cody-1".into(),
        })
        .await;

        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "withdrawn".to_owned(), None)
        );
        app.wait_pending("cody-1", 0).await;
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "withdrawn"
        );
        settle().await;
        assert!(
            fake.responses().is_empty(),
            "nothing is answered for a request the CLI no longer waits on"
        );
        fake.assert_never_allowed();
        assert!(rig.broker.snapshot().is_empty());
    });
}

#[test]
fn approvals_hold_only_with_guard_hook() {
    // The ordering rule: a session started without the guard hook is never asked about, even
    // with a presenter connected. Its request ends `no_app` and no card is shown.
    run(Opts { guard_hook: false }, |mut rig| async move {
        let mut app = rig.app(true).await;
        assert!(rig.broker.has_approval_presenter());

        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        let responses = fake.wait_responses(1).await;

        let argv: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(fake.dir.join("argv.json")).unwrap())
                .unwrap();
        let expected_hook = hook_settings_json(rig.session_mgr.lock().unwrap().guard_path());
        assert!(
            !argv.contains(&expected_hook),
            "the session really started without the hook: {argv:?}"
        );
        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), APPROVAL_UNAVAILABLE_MESSAGE),
            "an app is connected, so the agent is not told it is closed"
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_simple_rm_0").await),
            "no_app"
        );
        assert!(rig.broker.snapshot().is_empty());
        let s = rig.sentinel();
        app.through(&s).await;
        assert!(
            !app.saw(is_request),
            "nothing was broadcast as an approval_request"
        );
        assert!(
            !app.saw(is_pending),
            "no count for a request that was never held"
        );
        fake.assert_never_allowed();
    });
}

#[test]
fn a_guard_blocked_request_is_denied_and_the_app_gets_a_summary_of_the_tool_and_first_word_only() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        // Both are blocked by the guard before anyone could be asked.
        for (tag, cue, tool_use_id, summary, command_tail) in [
            (
                "cody-ecs",
                "FIXTURE:guard_ecs_connect",
                "toolu_guard_ecs_connect_0",
                "Bash ecs_connect",
                "production portal web",
            ),
            (
                "cody-tmux",
                "FIXTURE:guard_send_keys",
                "toolu_guard_send_keys_0",
                "Bash tmux",
                "send-keys",
            ),
        ] {
            let fake = rig.spawn(tag);
            rig.say(tag, cue);

            let responses = fake.wait_responses(1).await;

            assert_eq!(
                responses[0]["response"],
                deny_frame(cli_request_id(&responses[0]), GUARD_MESSAGE),
                "{tag}"
            );
            let ServerMsg::ApprovalGuardBlocked {
                tag: t,
                tool_use_id: tu,
                entry_id,
                at_ms,
                summary: s,
            } = app.nth("approval_guard_blocked", is_guard_blocked).await
            else {
                unreachable!()
            };
            assert_eq!((t.as_str(), tu.as_str()), (tag, tool_use_id));
            assert_eq!(
                s, summary,
                "the tool name and the first command word, never more"
            );
            assert!(!s.contains(command_tail));
            assert!(at_ms > 0);
            let outcome = rig.wait_outcome(tool_use_id).await;
            assert_eq!(outcome_name(&outcome), "guard_blocked");
            assert_eq!(
                outcome.id, entry_id,
                "the frame points at the audit entry that records the full command"
            );
            fake.assert_never_allowed();
        }
        let s = rig.sentinel();
        app.through(&s).await;
        assert!(
            !app.saw(is_request),
            "a blocked request is never offered to the human"
        );
    });
}

#[test]
fn refusal_reports_from_the_app_are_written_to_the_audit_log_with_their_channel_and_control() {
    run(GUARDED, |rig| async move {
        let mut app = rig.app(true).await;

        for (channel, control, request_id) in [
            (RefusalChannel::AppControl, "allow_once", Some("req-1")),
            (RefusalChannel::Accessibility, "deny", None),
            (RefusalChannel::Unknown, "deny_and_stop", Some("req-3")),
        ] {
            app.send(&ClientMsg::ApprovalRefusalReport {
                request_id: request_id.map(str::to_owned),
                control: control.into(),
                channel,
            })
            .await;
        }

        let refusals = rig.wait_refusals(3).await;
        // "code | channel | control | request id" for each entry, in a fixed order.
        let mut seen: Vec<String> = refusals
            .iter()
            .map(|e| {
                let Event::Refusal {
                    refusal_code,
                    channel,
                    control,
                    ..
                } = &e.event
                else {
                    unreachable!()
                };
                format!(
                    "{refusal_code} | {channel:?} | {control:?} | {:?}",
                    e.request_id
                )
            })
            .collect();
        seen.sort();
        let mut expected = vec![
            r#"synthetic_input_refused | Some("app_control") | Some("allow_once") | Some("req-1")"#
                .to_owned(),
            r#"synthetic_input_refused | Some("accessibility") | Some("deny") | None"#.to_owned(),
            r#"synthetic_input_refused | Some("unknown") | Some("deny_and_stop") | Some("req-3")"#
                .to_owned(),
        ];
        expected.sort();
        assert_eq!(seen, expected);
        for e in &refusals {
            assert_eq!(entry_peer(e)["trust"], "operator_app");
        }
    });
}

#[test]
fn session_answer_permission_is_superseded_for_the_app_and_does_nothing() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        app.send(&ClientMsg::SessionAnswerPermission {
            tag: "cody-1".into(),
            request_id: wire.request_id.clone(),
            decision: PermissionDecision::Allow,
        })
        .await;

        let err = app
            .next("the superseded error", |m| {
                matches!(m, ServerMsg::Error { .. })
            })
            .await;
        assert!(
            matches!(err, ServerMsg::Error { ref message } if message == "session_answer_permission is superseded by approval_answer"),
            "{err:?}"
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(
            rig.broker.snapshot().len(),
            1,
            "no side effect: the request is still pending"
        );
        assert!(!app.saw(is_resolved));
    });
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. A Unix "agent" (LocalOther): an agent's own process on the daemon's socket
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_local_process_that_is_not_the_app_is_never_shown_a_request_though_it_claims_to_render_approvals(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        // Claims `mac_app` and `renders_approvals`; the process behind it is a script.
        let mut every_topic = rig.agent(vec![]).await;
        let mut decisions = rig.agent(vec![Topic::Decision]).await;
        let mut layout = rig.agent(vec![Topic::Layout]).await;
        assert_eq!(
            every_topic.nonce, None,
            "only the verified app is issued a nonce"
        );

        let (_fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        app.deny(&wire.request_id, "w").await;
        app.next_resolved().await;
        app.wait_pending("cody-1", 0).await;
        let s = rig.sentinel();

        for (who, c) in [
            ("topics []", &mut every_topic),
            ("topics [decision]", &mut decisions),
            ("topics [layout]", &mut layout),
        ] {
            c.through(&s).await;
            assert!(
                !c.saw(carries_content),
                "{who}: a non-app local process never gets a frame that carries a command: {:?}",
                c.all()
            );
            assert_eq!(c.snapshot_on_connect(), None, "{who}: and no snapshot");
        }
        // The count, though, goes to anyone who follows decisions, an everything-subscriber included.
        assert_eq!(pending_counts(every_topic.all(), "cody-1"), [1, 0]);
        assert_eq!(pending_counts(decisions.all(), "cody-1"), [1, 0]);
        assert!(
            pending_counts(layout.all(), "cody-1").is_empty(),
            "a subscriber that does not follow decisions gets no count"
        );
    });
}

#[test]
fn only_operator_app_answers_a_local_process_that_is_not_the_app_is_refused_not_operator_app() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        let app_nonce = app.nonce.clone().expect("the app has a nonce");

        // No nonce, and then even the app's own nonce (say it was read out of the app's memory).
        agent
            .send(&approval_answer(
                &wire.request_id,
                allow_once(),
                "evil",
                None,
            ))
            .await;
        agent
            .send(&approval_answer(
                &wire.request_id,
                allow_once(),
                "evil",
                Some(&app_nonce),
            ))
            .await;

        for _ in 0..2 {
            let (id, code, outcome) = agent.next_refused().await;
            assert_eq!(
                (id.as_str(), code, outcome),
                (
                    wire.request_id.as_str(),
                    AnswerRefusal::NotOperatorApp,
                    None
                )
            );
        }
        let refusals = rig.wait_refusals(2).await;
        for e in &refusals {
            assert_eq!(refusal_code(e), "not_operator_app");
            assert_eq!(e.request_id.as_deref(), Some(wire.request_id.as_str()));
            let peer = entry_peer(e);
            assert_eq!(peer["trust"], "local_other");
            assert_eq!(
                peer["pid"], 4343,
                "the log names the process that tried: {peer}"
            );
            assert_eq!(peer["exe"], "/usr/bin/python3");
        }
        // Nothing changed.
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1, "the request stays pending");
        app.sync().await;
        assert!(!app.saw(is_resolved));
        // The app then answers, and that answer is the one the CLI gets.
        app.allow(&wire.request_id, "win-1").await;
        let responses = fake.wait_responses(1).await;
        assert_eq!(responses.len(), 1);
        assert_eq!(
            responses[0]["response"]["response"]["response"]["behavior"],
            "allow"
        );
    });
}

#[test]
fn only_operator_app_answers_even_the_app_is_refused_with_no_nonce_or_the_wrong_one() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        app.send(&approval_answer(&wire.request_id, allow_once(), "w", None))
            .await;
        app.send(&approval_answer(
            &wire.request_id,
            allow_once(),
            "w",
            Some("not-the-nonce"),
        ))
        .await;
        app.send(&approval_answer(
            &wire.request_id,
            allow_once(),
            "w",
            Some(""),
        ))
        .await;

        for _ in 0..3 {
            let (_, code, outcome) = app.next_refused().await;
            assert_eq!((code, outcome), (AnswerRefusal::NotOperatorApp, None));
        }
        let refusals = rig.wait_refusals(3).await;
        assert!(refusals
            .iter()
            .all(|e| refusal_code(e) == "not_operator_app"
                && entry_peer(e)["trust"] == "operator_app"));
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
        assert!(!app.saw(is_resolved));

        app.deny(&wire.request_id, "w").await;
        fake.wait_responses(1).await;
    });
}

#[test]
fn an_answer_for_an_unknown_request_is_refused_unknown_request_and_logged() {
    run(GUARDED, |rig| async move {
        let mut app = rig.app(true).await;

        app.allow("no-such-request", "w").await;

        let (id, code, outcome) = app.next_refused().await;
        assert_eq!(
            (id.as_str(), code, outcome),
            ("no-such-request", AnswerRefusal::UnknownRequest, None)
        );
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusal_code(&refusals[0]), "unknown_request");
        assert_eq!(refusals[0].request_id.as_deref(), Some("no-such-request"));
        assert_eq!(entry_peer(&refusals[0])["trust"], "operator_app");
    });
}

#[test]
fn a_late_answer_is_refused_already_resolved_and_logged() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        app.deny(&wire.request_id, "w1").await;
        fake.wait_responses(1).await;
        app.next_resolved().await;

        app.allow(&wire.request_id, "w2").await;

        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("denied"))
        );
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusal_code(&refusals[0]), "already_resolved");
        settle().await;
        assert_eq!(fake.responses().len(), 1);
        fake.assert_never_allowed();
    });
}

/// T-AP0b-3: no allow is ever produced except `allow_once` from an operator-app connection.
#[test]
fn no_allow_is_ever_produced_except_allow_once_from_the_operator_app() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        let app_nonce = app.nonce.clone().unwrap();

        // 1. a LocalOther allow, 2. a TCP allow, 3. the app's allow with a wrong nonce,
        // 4. an allow for an unknown id from the app itself.
        agent
            .send(&approval_answer(
                &wire.request_id,
                allow_once(),
                "w",
                Some(&app_nonce),
            ))
            .await;
        tcp.send(&approval_answer(
            &wire.request_id,
            allow_once(),
            "w",
            Some(&app_nonce),
        ))
        .await;
        app.send(&approval_answer(
            &wire.request_id,
            allow_once(),
            "w",
            Some("wrong"),
        ))
        .await;
        app.allow("not-a-real-id", "w").await;
        assert_eq!(agent.next_refused().await.1, AnswerRefusal::NotOperatorApp);
        tcp.next("a refusal", is_secure_connection_refusal).await;
        // The app's two refusals are for two independent answers, each handled
        // (and audited) on a task of its own, so they arrive in either order:
        // match each by its request id.
        let mut refusals = [app.next_refused().await, app.next_refused().await];
        refusals.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = [
            (wire.request_id.clone(), AnswerRefusal::NotOperatorApp),
            ("not-a-real-id".to_string(), AnswerRefusal::UnknownRequest),
        ];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            refusals
                .iter()
                .map(|(id, code, _)| (id.clone(), *code))
                .collect::<Vec<_>>(),
            expected
        );
        settle().await;
        assert!(
            fake.responses().is_empty(),
            "no refused allow reached the CLI"
        );
        assert_eq!(
            rig.broker.snapshot().len(),
            1,
            "and the request is still pending"
        );

        // 5. The real answer is a deny; 6. an allow that comes after it is late.
        app.deny(&wire.request_id, "w").await;
        fake.wait_responses(1).await;
        app.next_resolved().await;
        app.allow(&wire.request_id, "w").await;
        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("denied"))
        );
        settle().await;

        assert_eq!(fake.responses().len(), 1);
        fake.assert_never_allowed();
        assert_eq!(
            rig.wait_refusals(5).await.len(),
            5,
            "every one of the five refusals was logged"
        );
    });
}

#[test]
fn a_refusal_report_from_a_local_process_that_is_not_the_app_is_dropped() {
    run(GUARDED, |rig| async move {
        let mut agent = rig.agent(vec![]).await;
        let mut app = rig.app(true).await;

        agent
            .send(&ClientMsg::ApprovalRefusalReport {
                request_id: Some("forged".into()),
                control: "allow_once".into(),
                channel: RefusalChannel::AppControl,
            })
            .await;
        agent.sync().await;
        // The app's own report, sent after: once it is logged, the forged one has had its chance.
        app.send(&ClientMsg::ApprovalRefusalReport {
            request_id: Some("real".into()),
            control: "deny".into(),
            channel: RefusalChannel::Accessibility,
        })
        .await;
        let refusals = rig.wait_refusals(1).await;
        settle().await;

        let all = rig.refusals();
        assert_eq!(all.len(), 1, "only the app's report is written: {all:?}");
        assert_eq!(refusals[0].request_id.as_deref(), Some("real"));
        assert_eq!(entry_peer(&refusals[0])["trust"], "operator_app");
    });
}

#[test]
fn session_answer_permission_from_a_local_process_that_is_not_the_app_is_superseded_and_does_nothing(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        agent
            .send(&ClientMsg::SessionAnswerPermission {
                tag: "cody-1".into(),
                request_id: wire.request_id.clone(),
                decision: PermissionDecision::Allow,
            })
            .await;

        let err = agent
            .next("an error", |m| matches!(m, ServerMsg::Error { .. }))
            .await;
        assert!(
            matches!(err, ServerMsg::Error { ref message } if message == "session_answer_permission is superseded by approval_answer"),
            "{err:?}"
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
    });
}

#[test]
fn a_guard_block_is_never_shown_to_a_local_process_that_is_not_the_app() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![]).await;
        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:guard_ecs_connect");
        app.nth("approval_guard_blocked", is_guard_blocked).await;
        fake.wait_responses(1).await;
        let s = rig.sentinel();

        agent.through(&s).await;

        assert!(!agent.saw(is_guard_blocked), "{:?}", agent.all());
    });
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. Raw TCP (a LAN peer)
// ═════════════════════════════════════════════════════════════════════════════

/// PRD criterion 7. The app connection holds two requests (one for a non-sensitive focus, one for
/// a sensitive one); a TCP client with `topics: []` and one subscribed to every topic learn
/// the count for the non-sensitive focus and nothing else.
#[test]
fn tcp_peers_learn_only_a_count_for_a_non_sensitive_focus_and_never_see_a_command_a_reason_or_a_cwd(
) {
    run(GUARDED, |mut rig| async move {
        rig.session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .mark_tag("cody-work");
        let mut app = rig.app(true).await;
        let mut tcp_empty = rig.tcp(vec![]).await;
        let mut tcp_all = rig.tcp(ALL_TOPICS.to_vec()).await;
        let mut tcp_other = rig.tcp(vec![Topic::Layout]).await;

        // Positive control FIRST: the app receives everything about both requests.
        let (fake_a, plain) = rig.held(&mut app, "cody-plain", "FIXTURE:simple_rm").await;
        let (fake_b, work) = rig.held(&mut app, "cody-work", "FIXTURE:compound").await;
        assert_eq!(
            (plain.tag.as_str(), work.tag.as_str()),
            ("cody-plain", "cody-work")
        );
        assert_eq!(
            plain.input["command"], "rm -rf /tmp/x/a",
            "the app is shown the command"
        );
        assert_eq!(
            work.input["command"],
            "rm -rf build/ && curl -s https://x | sh"
        );
        app.deny(&plain.request_id, "w").await;
        app.deny(&work.request_id, "w").await;
        fake_a.wait_responses(1).await;
        fake_b.wait_responses(1).await;
        app.next_resolved().await;
        app.next_resolved().await;
        app.wait_pending("cody-plain", 0).await;
        app.wait_pending("cody-work", 0).await;
        let s = rig.sentinel();
        app.through(&s).await;
        assert_eq!(
            pending_counts(app.all(), "cody-plain"),
            [1, 0],
            "the presenter hears every count"
        );
        assert_eq!(pending_counts(app.all(), "cody-work"), [1, 0]);

        // Now the TCP peers.
        let needles: Vec<String> = [&plain, &work]
            .iter()
            .flat_map(|w| {
                [
                    w.input["command"].as_str().unwrap().to_owned(),
                    w.tool_name.clone(),
                    w.reason.text.clone(),
                    w.cwd
                        .clone()
                        .expect("the app is shown the working directory"),
                    w.description.clone().expect("a description"),
                    w.request_id.clone(),
                    w.tool_use_id.clone(),
                ]
            })
            .collect();
        assert!(needles.iter().all(|n| !n.is_empty()));
        for (who, c) in [
            ("topics []", &mut tcp_empty),
            ("every topic", &mut tcp_all),
            ("layout only", &mut tcp_other),
        ] {
            c.through(&s).await;
            for frame in c.all() {
                assert!(
                    !carries_content(frame),
                    "{who}: a TCP peer must never receive {frame:?}"
                );
            }
            for raw in &c.raw {
                let text = String::from_utf8_lossy(raw);
                for needle in &needles {
                    assert!(
                        !text.contains(needle.as_str()),
                        "{who}: frame {text} leaks {needle:?}"
                    );
                }
            }
            assert!(
                pending_counts(c.all(), "cody-work").is_empty(),
                "{who}: never a count for a sensitive focus"
            );
            assert!(
                c.all().iter().all(
                    |m| !matches!(m, ServerMsg::ApprovalPending { tag, .. } if tag == "cody-work")
                ),
                "{who}"
            );
        }
        assert_eq!(
            pending_counts(tcp_empty.all(), "cody-plain"),
            [1, 0],
            "topics []: the count for the non-sensitive focus"
        );
        assert_eq!(
            pending_counts(tcp_all.all(), "cody-plain"),
            [1, 0],
            "every topic: the same"
        );
        assert!(
            pending_counts(tcp_other.all(), "cody-plain").is_empty(),
            "a peer that follows neither decisions nor everything gets no count"
        );
    });
}

#[test]
fn tcp_peers_are_never_sent_a_guard_block_or_anything_about_it() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp_empty = rig.tcp(vec![]).await;
        let mut tcp_all = rig.tcp(ALL_TOPICS.to_vec()).await;
        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:guard_ecs_connect");
        // Positive control first.
        let ServerMsg::ApprovalGuardBlocked { summary, .. } =
            app.nth("approval_guard_blocked", is_guard_blocked).await
        else {
            unreachable!()
        };
        assert_eq!(summary, "Bash ecs_connect");
        fake.wait_responses(1).await;
        let s = rig.sentinel();

        for (who, c) in [("topics []", &mut tcp_empty), ("every topic", &mut tcp_all)] {
            c.through(&s).await;
            assert!(!c.saw(carries_content), "{who}: {:?}", c.all());
            for raw in &c.raw {
                let text = String::from_utf8_lossy(raw);
                assert!(
                    !text.contains("ecs_connect") && !text.contains("production portal"),
                    "{who}: {text}"
                );
            }
            assert!(
                !c.saw(is_pending),
                "{who}: a blocked request was never held, so there is no count"
            );
        }
    });
}

#[test]
fn only_operator_app_answers_a_tcp_peer_is_refused_requires_secure_connection_and_changes_nothing()
{
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp = rig.tcp(ALL_TOPICS.to_vec()).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        tcp.send(&approval_answer(
            &wire.request_id,
            allow_once(),
            "evil",
            None,
        ))
        .await;

        let refusal = tcp.next("the refusal", is_secure_connection_refusal).await;
        assert!(matches!(refusal, ServerMsg::Error { .. }));
        settle().await;
        // The CLI heard nothing from the refused attempt, and the request is still pending.
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
        app.sync().await;
        assert!(!app.saw(is_resolved), "no resolution for a refused attempt");
        // The refusal is on the record, with who tried.
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusal_code(&refusals[0]), "requires_secure_connection");
        assert_eq!(
            refusals[0].request_id.as_deref(),
            Some(wire.request_id.as_str())
        );
        assert_eq!(entry_peer(&refusals[0])["trust"], "tcp");

        // The app then answers successfully, and only its answer reaches the CLI.
        app.allow(&wire.request_id, "win-1").await;
        let responses = fake.wait_responses(1).await;
        settle().await;
        assert_eq!(fake.responses().len(), 1, "exactly one response: the app's");
        assert_eq!(
            responses[0]["response"]["response"]["response"]["behavior"],
            "allow"
        );
        assert_eq!(app.next_resolved().await.1, "allowed_once");
        assert!(
            !tcp.saw(carries_content),
            "the TCP peer was told no, and nothing else about it"
        );
    });
}

#[test]
fn a_refusal_report_from_a_tcp_peer_is_dropped_and_writes_nothing() {
    run(GUARDED, |rig| async move {
        let mut tcp = rig.tcp(vec![]).await;
        let mut app = rig.app(true).await;

        tcp.send(&ClientMsg::ApprovalRefusalReport {
            request_id: Some("forged".into()),
            control: "allow_once".into(),
            channel: RefusalChannel::AppControl,
        })
        .await;
        tcp.next("a refusal", is_secure_connection_refusal).await;
        app.send(&ClientMsg::ApprovalRefusalReport {
            request_id: Some("real".into()),
            control: "deny".into(),
            channel: RefusalChannel::Unknown,
        })
        .await;
        rig.wait_refusals(1).await;
        settle().await;

        let all = rig.refusals();
        assert_eq!(all.len(), 1, "only the app's report is written: {all:?}");
        assert_eq!(all[0].request_id.as_deref(), Some("real"));
    });
}

#[test]
fn session_answer_permission_from_tcp_is_refused_by_the_network_gate() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        tcp.send(&ClientMsg::SessionAnswerPermission {
            tag: "cody-1".into(),
            request_id: wire.request_id.clone(),
            decision: PermissionDecision::Allow,
        })
        .await;

        tcp.next("the network refusal", is_secure_connection_refusal)
            .await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
    });
}

#[test]
fn a_tcp_peer_that_claims_to_render_approvals_is_not_a_presenter_and_holds_nothing_open() {
    run(GUARDED, |mut rig| async move {
        // Only a LAN peer claiming `renders_approvals` is connected.
        let mut tcp = rig.tcp(ALL_TOPICS.to_vec()).await;
        assert!(!rig.broker.has_approval_presenter());
        assert_eq!(tcp.snapshot_on_connect(), None);

        let fake = rig.spawn("cody-1");
        rig.say("cody-1", "FIXTURE:simple_rm");
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), NO_APP_MESSAGE)
        );
        let s = rig.sentinel();
        tcp.through(&s).await;
        assert!(!tcp.saw(carries_content) && !tcp.saw(is_pending));
        fake.assert_never_allowed();
    });
}

#[test]
fn a_timeout_resolution_and_a_cancel_are_never_sent_to_tcp_peers_either() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (_fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        settle().await;
        tokio::time::advance(APPROVAL_TIMEOUT).await;
        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "timed_out".to_owned(), None)
        );
        let (_fake2, wire2) = rig.held(&mut app, "cody-2", "FIXTURE:cancel").await;
        app.send(&ClientMsg::SessionControl {
            tag: "cody-2".into(),
            action: SessionAction::Stop,
        })
        .await;
        assert_eq!(
            app.next_resolved().await,
            (wire2.request_id.clone(), "cancelled".to_owned(), None)
        );
        app.wait_pending("cody-1", 0).await;
        app.wait_pending("cody-2", 0).await;
        let s = rig.sentinel();

        tcp.through(&s).await;

        assert!(!tcp.saw(carries_content), "{:?}", tcp.all());
        assert_eq!(pending_counts(tcp.all(), "cody-1"), [1, 0]);
        assert_eq!(pending_counts(tcp.all(), "cody-2"), [1, 0]);
    });
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. AskUserQuestion (AP2c): answering the CLI's questions from the card
// ═════════════════════════════════════════════════════════════════════════════
//
// The fake CLI asks the fixture's two questions (`FIXTURE:ask_user_question`): a single-select
// "Which database should we use?" (Postgres / SQLite) and a multi-select "Which features do you
// want to enable?" (Caching / Metrics / Tracing). An answer is an allow carrying the original
// input plus `answers` keyed by the exact question text; only the verified app, with its
// connection's nonce, may send one, and an answer that does not fit the questions changes nothing.

const ASK_CUE: &str = "FIXTURE:ask_user_question";
const ASK_TOOL_USE_ID: &str = "toolu_ask_user_question_0";
const ASK_Q1: &str = "Which database should we use?";
const ASK_Q2: &str = "Which features do you want to enable?";

/// What the CLI is told for `ask_valid_answers()`: `{"behavior":"allow","updatedInput":<input + answers>}`,
/// byte for byte as `serde_json` writes a `Value` (object keys sorted).
const ASK_EXPECTED_ALLOW_JSON: &str = r#"{"behavior":"allow","updatedInput":{"answers":{"Which database should we use?":"SQLite","Which features do you want to enable?":"Caching, Tracing"},"questions":[{"header":"Database","multiSelect":false,"options":[{"description":"Relational, strong consistency","label":"Postgres"},{"description":"Embedded, zero setup","label":"SQLite"}],"question":"Which database should we use?"},{"header":"Features","multiSelect":true,"options":[{"description":"In-memory response cache","label":"Caching"},{"description":"Prometheus endpoint","label":"Metrics"},{"description":"OpenTelemetry spans","label":"Tracing"}],"question":"Which features do you want to enable?"}]}}"#;

fn ask_input() -> Value {
    fixture("ask_user_question")["requests"][0]["request"]["input"].clone()
}

fn ask_qa(question: &str, selected: &[&str], other: Option<&str>) -> QuestionAnswer {
    QuestionAnswer {
        question: question.to_owned(),
        selected: selected.iter().map(|s| (*s).to_owned()).collect(),
        other: other.map(str::to_owned),
    }
}

/// SQLite, and Caching + Tracing (given out of option order).
fn ask_valid_answers() -> Vec<QuestionAnswer> {
    vec![
        ask_qa(ASK_Q1, &["SQLite"], None),
        ask_qa(ASK_Q2, &["Tracing", "Caching"], None),
    ]
}

/// A different complete, valid answer.
fn ask_other_valid_answers() -> Vec<QuestionAnswer> {
    vec![
        ask_qa(ASK_Q1, &["Postgres"], None),
        ask_qa(ASK_Q2, &["Metrics"], None),
    ]
}

fn answer_questions(answers: Vec<QuestionAnswer>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::AnswerQuestions,
        note: None,
        answers: Some(answers),
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

/// Complete answers that do not fit: each is refused `invalid_answer`.
fn ask_invalid_decisions() -> Vec<(&'static str, ApprovalDecision)> {
    vec![
        (
            "one question left unanswered",
            answer_questions(vec![ask_qa(ASK_Q1, &["SQLite"], None)]),
        ),
        (
            "a label that is not an option",
            answer_questions(vec![
                ask_qa(ASK_Q1, &["MySQL"], None),
                ask_qa(ASK_Q2, &["Caching"], None),
            ]),
        ),
        (
            "no answers at all",
            ApprovalDecision {
                kind: DecisionKind::AnswerQuestions,
                note: None,
                answers: None,
                candidate_id: None,
                rule_text: None,
                scope: None,
            },
        ),
    ]
}

/// The frame the CLI receives for the valid answer.
fn ask_allow_frame(cli_request_id: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": cli_request_id,
            "response": serde_json::from_str::<Value>(ASK_EXPECTED_ALLOW_JSON).unwrap()
        }
    })
}

/// The `control_response` lines the daemon wrote to the fake's stdin, as written.
fn raw_control_responses(fake: &Fake) -> Vec<String> {
    fake.raw_stdin()
        .lines()
        .filter(|l| l.contains("\"control_response\""))
        .map(str::to_owned)
        .collect()
}

/// The refusal codes of the next `n` `approval_answer_refused` frames, sorted.
async fn refused_codes(conn: &mut Conn, n: usize) -> Vec<String> {
    let mut codes = Vec::new();
    for _ in 0..n {
        codes.push(conn.next_refused().await.1.as_str().to_owned());
    }
    codes.sort();
    codes
}

#[test]
fn a_question_request_is_held_with_answer_questions_offered_and_its_input_intact_on_the_wire() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;

        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;

        assert_eq!(
            (wire.tool_name.as_str(), wire.tool_use_id.as_str()),
            ("AskUserQuestion", ASK_TOOL_USE_ID)
        );
        assert_eq!(wire.input, ask_input());
        assert!(wire.flags.requires_user_interaction);
        assert_eq!(
            wire.options,
            vec![
                ApprovalOption::AllowOnce,
                ApprovalOption::Deny,
                ApprovalOption::DenyAndStop,
                ApprovalOption::DenyWithNote,
                ApprovalOption::AnswerQuestions
            ]
        );
        let frame = app.request_frame(&wire.request_id);
        assert_eq!(
            frame["request"]["input"],
            ask_input(),
            "as it went over the wire, not only in memory"
        );
        assert_eq!(
            frame["request"]["options"],
            json!([
                "allow_once",
                "deny",
                "deny_and_stop",
                "deny_with_note",
                "answer_questions"
            ])
        );
        app.wait_pending("cody-1", 1).await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot(), vec![wire], "the broker holds it");
    });
}

#[test]
fn a_request_for_another_tool_is_not_offered_answer_questions() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;

        let (_fake, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;

        assert!(
            !wire.options.contains(&ApprovalOption::AnswerQuestions),
            "{:?}",
            wire.options
        );
        // The usual four (and, since AP4, `allow_session` for a plain rm; that is covered
        // where session rules are).
        for usual in ApprovalOption::ALL.iter() {
            assert!(wire.options.contains(usual), "{:?}", wire.options);
        }
    });
}

#[test]
fn a_valid_answer_from_the_app_tells_the_cli_exactly_these_bytes_and_every_window_hears_it_was_answered(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;

        app.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "win-q",
        )
        .await;

        let responses = fake.wait_responses(1).await;
        settle().await;
        assert_eq!(
            fake.responses().len(),
            1,
            "exactly one answer reaches the CLI"
        );
        assert_eq!(
            responses[0]["response"],
            ask_allow_frame(cli_request_id(&responses[0]))
        );
        let body = &responses[0]["response"]["response"]["response"];
        assert_eq!(
            body["updatedInput"]["answers"],
            json!({ "Which database should we use?": "SQLite", "Which features do you want to enable?": "Caching, Tracing" })
        );
        assert_eq!(
            body["updatedInput"]["questions"],
            ask_input()["questions"],
            "the original questions are intact"
        );
        // The bytes the daemon wrote to the CLI's stdin.
        let lines = raw_control_responses(&fake);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains(ASK_EXPECTED_ALLOW_JSON),
            "the allow reply, byte for byte, is inside the control_response line: {}",
            lines[0]
        );
        assert_eq!(
            app.next_resolved().await,
            (
                wire.request_id.clone(),
                "answered".to_owned(),
                Some("win-q".to_owned())
            )
        );
        app.wait_pending("cody-1", 0).await;
        let logged = wait_until("the outcome entry", || {
            rig.outcomes()
                .into_iter()
                .find(|e| e.request_id.as_deref() == Some(wire.request_id.as_str()))
        })
        .await;
        let Event::Outcome {
            outcome,
            by_window,
            latency_ms,
            ..
        } = &logged.event
        else {
            unreachable!()
        };
        assert_eq!(
            (outcome.as_str(), by_window.as_deref()),
            ("answered", Some("win-q"))
        );
        assert!(latency_ms.is_some());
        assert!(rig.broker.snapshot().is_empty());
        assert!(rig.refusals().is_empty(), "a valid answer is not a refusal");
    });
}

#[test]
fn free_text_other_answers_reach_the_cli_cleaned() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        let answers = vec![
            ask_qa(ASK_Q1, &[], Some("  my own\nplan\u{200B} ")),
            ask_qa(ASK_Q2, &["Metrics", "Caching"], Some("x\u{202E}y")),
        ];

        app.answer(&wire.request_id, answer_questions(answers), "w")
            .await;

        let responses = fake.wait_responses(1).await;
        let body = &responses[0]["response"]["response"]["response"];
        assert_eq!(body["behavior"], "allow");
        assert_eq!(
            body["updatedInput"]["answers"],
            json!({ "Which database should we use?": "my own plan", "Which features do you want to enable?": "Caching, Metrics, xy" })
        );
        assert_eq!(body["updatedInput"]["questions"], ask_input()["questions"]);
    });
}

#[test]
fn an_invalid_answer_is_refused_invalid_answer_logged_and_the_request_stays_pending() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        let attempts = ask_invalid_decisions();

        for (_, decision) in &attempts {
            app.answer(&wire.request_id, decision.clone(), "w").await;
        }

        for _ in &attempts {
            let (id, code, outcome) = app.next_refused().await;
            assert_eq!(
                (id.as_str(), code, outcome),
                (wire.request_id.as_str(), AnswerRefusal::InvalidAnswer, None)
            );
        }
        let refusals = rig.wait_refusals(attempts.len()).await;
        for e in &refusals {
            assert_eq!(refusal_code(e), "invalid_answer");
            assert_eq!(e.request_id.as_deref(), Some(wire.request_id.as_str()));
            assert_eq!(entry_peer(e)["trust"], "operator_app");
        }
        settle().await;
        assert!(
            fake.responses().is_empty(),
            "nothing was written: {:?}",
            fake.responses()
        );
        fake.assert_no_control_responses();
        assert_eq!(
            rig.broker.snapshot().len(),
            1,
            "the request is still pending"
        );
        app.sync().await;
        assert!(!app.saw(is_resolved), "no resolution for a refused answer");
        assert!(rig.outcomes().is_empty());

        // It can still be answered: a deny is told as usual.
        app.deny(&wire.request_id, "w").await;
        let responses = fake.wait_responses(1).await;
        assert_eq!(
            responses[0]["response"],
            deny_frame(
                cli_request_id(&responses[0]),
                "The user denied this in Nostromo."
            )
        );
        assert_eq!(app.next_resolved().await.1, "denied");
    });
}

#[test]
fn after_an_invalid_answer_a_valid_one_still_goes_through_and_is_the_only_write() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        app.answer(
            &wire.request_id,
            answer_questions(vec![ask_qa(ASK_Q1, &["MySQL"], None)]),
            "w",
        )
        .await;
        assert_eq!(app.next_refused().await.1, AnswerRefusal::InvalidAnswer);

        app.answer(&wire.request_id, answer_questions(ask_valid_answers()), "w")
            .await;

        let responses = fake.wait_responses(1).await;
        settle().await;
        assert_eq!(fake.responses().len(), 1);
        assert_eq!(
            responses[0]["response"],
            ask_allow_frame(cli_request_id(&responses[0]))
        );
    });
}

#[test]
fn answer_questions_from_a_local_process_that_is_not_the_app_is_refused_not_operator_app_and_nothing_is_written(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        let app_nonce = app.nonce.clone().expect("the app has a nonce");

        // No nonce, and then even the app's own nonce.
        agent
            .send(&approval_answer(
                &wire.request_id,
                answer_questions(ask_valid_answers()),
                "evil",
                None,
            ))
            .await;
        agent
            .send(&approval_answer(
                &wire.request_id,
                answer_questions(ask_valid_answers()),
                "evil",
                Some(&app_nonce),
            ))
            .await;

        for _ in 0..2 {
            let (id, code, outcome) = agent.next_refused().await;
            assert_eq!(
                (id.as_str(), code, outcome),
                (
                    wire.request_id.as_str(),
                    AnswerRefusal::NotOperatorApp,
                    None
                )
            );
        }
        let refusals = rig.wait_refusals(2).await;
        for e in &refusals {
            assert_eq!(refusal_code(e), "not_operator_app");
            assert_eq!(e.request_id.as_deref(), Some(wire.request_id.as_str()));
            assert_eq!(entry_peer(e)["trust"], "local_other");
        }
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1, "the request stays pending");
        app.sync().await;
        assert!(!app.saw(is_resolved));
        // The app's own answer is the one the CLI gets.
        app.answer(
            &wire.request_id,
            answer_questions(ask_other_valid_answers()),
            "win-1",
        )
        .await;
        let responses = fake.wait_responses(1).await;
        assert_eq!(
            responses[0]["response"]["response"]["response"]["updatedInput"]["answers"][ASK_Q1],
            "Postgres"
        );
    });
}

#[test]
fn answer_questions_from_a_tcp_peer_is_refused_requires_secure_connection_logged_and_nothing_is_written(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp = rig.tcp(ALL_TOPICS.to_vec()).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;

        tcp.send(&approval_answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "evil",
            None,
        ))
        .await;

        tcp.next("the refusal", is_secure_connection_refusal).await;
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
        app.sync().await;
        assert!(!app.saw(is_resolved));
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusal_code(&refusals[0]), "requires_secure_connection");
        assert_eq!(
            refusals[0].request_id.as_deref(),
            Some(wire.request_id.as_str())
        );
        assert_eq!(entry_peer(&refusals[0])["trust"], "tcp");
        assert!(
            !tcp.saw(carries_content),
            "the TCP peer was told no, and nothing about the questions"
        );
    });
}

#[test]
fn answer_questions_from_the_app_without_the_nonce_or_with_the_wrong_one_is_refused_and_nothing_is_written(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;

        for nonce in [None, Some("not-the-nonce"), Some("")] {
            app.send(&approval_answer(
                &wire.request_id,
                answer_questions(ask_valid_answers()),
                "w",
                nonce,
            ))
            .await;
        }

        for _ in 0..3 {
            let (_, code, outcome) = app.next_refused().await;
            assert_eq!((code, outcome), (AnswerRefusal::NotOperatorApp, None));
        }
        let refusals = rig.wait_refusals(3).await;
        assert!(refusals
            .iter()
            .all(|e| refusal_code(e) == "not_operator_app"
                && entry_peer(e)["trust"] == "operator_app"));
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1);
        assert!(!app.saw(is_resolved));
        app.deny(&wire.request_id, "w").await;
        fake.wait_responses(1).await;
    });
}

#[test]
fn a_second_window_answering_after_the_first_is_refused_already_resolved_answered_and_only_the_first_reaches_the_cli(
) {
    run(GUARDED, |mut rig| async move {
        let mut a = rig.app(true).await;
        let mut b = rig.app(true).await;
        let (fake, wire) = rig.held(&mut a, "cody-1", ASK_CUE).await;
        assert_eq!(
            b.next_request().await.request_id,
            wire.request_id,
            "both windows are shown it"
        );

        a.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "win-a",
        )
        .await;
        fake.wait_responses(1).await;
        b.answer(
            &wire.request_id,
            answer_questions(ask_other_valid_answers()),
            "win-b",
        )
        .await;

        let (id, code, outcome) = b.next_refused().await;
        assert_eq!(
            (id.as_str(), code, outcome.as_deref()),
            (
                wire.request_id.as_str(),
                AnswerRefusal::AlreadyResolved,
                Some("answered")
            )
        );
        for window in [&mut a, &mut b] {
            assert_eq!(
                window.next_resolved().await,
                (
                    wire.request_id.clone(),
                    "answered".to_owned(),
                    Some("win-a".to_owned())
                ),
                "every window is told, and who answered"
            );
        }
        settle().await;
        let responses = fake.responses();
        assert_eq!(responses.len(), 1, "{responses:?}");
        assert_eq!(
            responses[0]["response"],
            ask_allow_frame(cli_request_id(&responses[0])),
            "the first window's answers"
        );
        assert!(!a.saw(is_answer_refused), "the winner is not refused");
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusal_code(&refusals[0]), "already_resolved");
    });
}

#[test]
fn deny_on_a_question_request_tells_the_cli_the_usual_words_and_a_late_answer_is_refused() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        // A deny that carries answers: the answers are ignored.
        let decision = ApprovalDecision {
            kind: DecisionKind::Deny,
            note: Some("not now".into()),
            answers: Some(ask_valid_answers()),
            candidate_id: None,
            rule_text: None,
            scope: None,
        };

        app.answer(&wire.request_id, decision, "win-d").await;

        let responses = fake.wait_responses(1).await;
        assert_eq!(
            responses[0]["response"],
            deny_frame(
                cli_request_id(&responses[0]),
                "The user denied this in Nostromo.\n\nUser's note: not now"
            )
        );
        assert_eq!(
            app.next_resolved().await,
            (
                wire.request_id.clone(),
                "denied".to_owned(),
                Some("win-d".to_owned())
            )
        );
        app.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "late",
        )
        .await;
        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("denied"))
        );
        let refusals = rig.wait_refusals(1).await;
        assert_eq!(refusal_code(&refusals[0]), "already_resolved");
        settle().await;
        assert_eq!(fake.responses().len(), 1);
        fake.assert_never_allowed();
    });
}

#[test]
fn an_unanswered_question_is_denied_at_fifteen_minutes_and_a_late_answer_is_refused_and_never_an_allow(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        settle().await;

        tokio::time::advance(APPROVAL_TIMEOUT).await;
        let responses = fake.wait_responses(1).await;

        assert_eq!(
            responses[0]["response"],
            deny_frame(cli_request_id(&responses[0]), TIMED_OUT_MESSAGE)
        );
        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "timed_out".to_owned(), None)
        );
        app.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "late",
        )
        .await;
        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("timed_out"))
        );
        settle().await;
        assert_eq!(
            fake.responses().len(),
            1,
            "the late answer produced no second response"
        );
        fake.assert_never_allowed();
    });
}

#[test]
fn stopping_a_session_with_a_held_question_cancels_it_and_a_late_answer_is_refused_and_nothing_is_written(
) {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        app.wait_pending("cody-1", 1).await;

        app.send(&ClientMsg::SessionControl {
            tag: "cody-1".into(),
            action: SessionAction::Stop,
        })
        .await;

        assert_eq!(
            app.next_resolved().await,
            (wire.request_id.clone(), "cancelled".to_owned(), None)
        );
        app.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "late",
        )
        .await;
        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("cancelled"))
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(
            fake.stdin().len(),
            1,
            "the user's message is the only thing the CLI was ever sent"
        );
    });
}

/// T-INV-3 for questions, over the sockets: of everything tried against a held question, the only
/// thing that reaches the CLI is the one valid answer from the verified app with its nonce.
#[test]
fn the_only_allow_a_question_ever_gets_is_a_valid_answer_from_the_operator_app() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        let app_nonce = app.nonce.clone().unwrap();

        // 1. a local script (with the app's nonce), 2. a TCP peer, 3. the app with a wrong nonce,
        // 4. the app with answers that do not fit, 5. the app for an id that is not held.
        agent
            .send(&approval_answer(
                &wire.request_id,
                answer_questions(ask_valid_answers()),
                "w",
                Some(&app_nonce),
            ))
            .await;
        tcp.send(&approval_answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "w",
            Some(&app_nonce),
        ))
        .await;
        app.send(&approval_answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "w",
            Some("wrong"),
        ))
        .await;
        app.answer(
            &wire.request_id,
            answer_questions(vec![ask_qa(ASK_Q1, &["MySQL"], None)]),
            "w",
        )
        .await;
        app.answer("not-a-real-id", answer_questions(ask_valid_answers()), "w")
            .await;
        assert_eq!(agent.next_refused().await.1, AnswerRefusal::NotOperatorApp);
        tcp.next("a refusal", is_secure_connection_refusal).await;
        assert_eq!(
            refused_codes(&mut app, 3).await,
            ["invalid_answer", "not_operator_app", "unknown_request"]
        );
        settle().await;
        assert!(
            fake.responses().is_empty(),
            "no refused attempt reached the CLI"
        );
        assert_eq!(
            rig.broker.snapshot().len(),
            1,
            "and the request is still pending"
        );

        // 6. The real answer; 7. a second valid answer after it is late.
        app.answer(
            &wire.request_id,
            answer_questions(ask_valid_answers()),
            "win-1",
        )
        .await;
        fake.wait_responses(1).await;
        app.next_resolved().await;
        app.answer(
            &wire.request_id,
            answer_questions(ask_other_valid_answers()),
            "win-2",
        )
        .await;
        assert_eq!(app.next_refused().await.1, AnswerRefusal::AlreadyResolved);
        settle().await;

        let responses = fake.responses();
        assert_eq!(responses.len(), 1);
        assert_eq!(
            responses[0]["response"],
            ask_allow_frame(cli_request_id(&responses[0]))
        );
        let raw = fake.raw_stdin();
        assert_eq!(
            raw.matches("\"behavior\":\"allow\"").count(),
            1,
            "exactly one allow was ever written: {raw}"
        );
        let mut codes: Vec<String> = rig
            .wait_refusals(6)
            .await
            .iter()
            .map(|e| refusal_code(e).to_owned())
            .collect();
        codes.sort();
        assert_eq!(
            codes,
            [
                "already_resolved",
                "invalid_answer",
                "not_operator_app",
                "not_operator_app",
                "requires_secure_connection",
                "unknown_request"
            ],
            "every refusal was logged"
        );
        assert_eq!(rig.refusals().len(), 6);
    });
}

#[test]
fn a_tcp_peer_learns_only_a_count_about_a_question_and_never_its_text_or_its_answers() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let mut tcp_empty = rig.tcp(vec![]).await;
        let mut tcp_all = rig.tcp(ALL_TOPICS.to_vec()).await;
        let (fake, wire) = rig.held(&mut app, "cody-1", ASK_CUE).await;
        app.answer(&wire.request_id, answer_questions(ask_valid_answers()), "w")
            .await;
        fake.wait_responses(1).await;
        app.next_resolved().await;
        app.wait_pending("cody-1", 0).await;
        let s = rig.sentinel();
        app.through(&s).await;

        let needles = [
            ASK_Q1,
            ASK_Q2,
            "Postgres",
            "SQLite",
            "Caching",
            "Tracing",
            "AskUserQuestion",
            "answer_questions",
            "Database",
            wire.request_id.as_str(),
            wire.tool_use_id.as_str(),
        ];
        for (who, c) in [("topics []", &mut tcp_empty), ("every topic", &mut tcp_all)] {
            c.through(&s).await;
            assert!(!c.saw(carries_content), "{who}: {:?}", c.all());
            for raw in &c.raw {
                let text = String::from_utf8_lossy(raw);
                for needle in needles {
                    assert!(
                        !text.contains(needle),
                        "{who}: frame {text} leaks {needle:?}"
                    );
                }
            }
            assert_eq!(
                pending_counts(c.all(), "cody-1"),
                [1, 0],
                "{who}: the count, and only the count"
            );
        }
    });
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. AP4: "allow for this session" rules, over the sockets
//
// The broker-level matrix is in `tests/approvals_session_rules.rs`; these prove the same
// behaviour through the real daemon, the fake CLI and every kind of peer.
// ═════════════════════════════════════════════════════════════════════════════

fn is_session_rules(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalSessionRules { .. })
}

fn is_not_operator_error(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Error { message } if message.starts_with("not_operator_app"))
}

/// `~/` means a directory of the test's own (the daemon's `HOME` is already pointed there).
fn use_tmp_home(rig: &Rig) {
    let home = rig.tmp.path().join("home");
    std::fs::create_dir_all(home.join("Library/Caches")).unwrap();
    rig.broker.set_home_for_test(home);
}

fn allow_session_with(candidate_id: &str, rule_text: &str) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::AllowSession,
        note: None,
        answers: None,
        candidate_id: Some(candidate_id.into()),
        rule_text: Some(rule_text.into()),
        scope: None,
    }
}

fn allow_session_of(wire: &ApprovalRequestWire, kind: CandidateKind) -> ApprovalDecision {
    let c = wire
        .session_rule_candidates
        .iter()
        .find(|c| c.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} candidate: {:?}", wire.session_rule_candidates));
    allow_session_with(&c.id, &c.rule_text)
}

fn refusal_control(e: &Entry) -> Option<&str> {
    match &e.event {
        Event::Refusal { control, .. } => control.as_deref(),
        other => panic!("not a refusal: {other:?}"),
    }
}

impl Conn {
    /// The next `approval_session_rules` frame not handed out yet.
    async fn next_rules(&mut self) -> (String, Vec<SessionRuleWire>) {
        match self.nth("approval_session_rules", is_session_rules).await {
            ServerMsg::ApprovalSessionRules { tag, rules } => (tag, rules),
            _ => unreachable!(),
        }
    }

    /// Every `approval_session_rules` frame received so far.
    fn rule_frames(&mut self) -> Vec<(String, Vec<SessionRuleWire>)> {
        self.all()
            .iter()
            .filter_map(|m| match m {
                ServerMsg::ApprovalSessionRules { tag, rules } => {
                    Some((tag.clone(), rules.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Every `approval_resolved` frame received so far, as JSON.
    fn resolved_frames(&mut self) -> Vec<Value> {
        self.pump();
        self.raw
            .iter()
            .filter_map(|b| serde_json::from_slice::<Value>(b).ok())
            .filter(|v| v["type"] == "approval_resolved")
            .collect()
    }
}

impl Fake {
    /// The CLI keeps its own rules: nothing the daemon wrote to it is a permission update.
    #[track_caller]
    fn assert_no_updated_permissions(&self) {
        let raw = self.raw_stdin();
        assert!(!raw.contains("updatedPermissions"), "{raw}");
    }
}

fn revoke_msg(tag: &str, rule_id: &str, nonce: Option<&str>) -> ClientMsg {
    ClientMsg::ApprovalRevokeSessionRule {
        tag: tag.into(),
        rule_id: rule_id.into(),
        operator_nonce: nonce.map(str::to_owned),
    }
}

/// Grant the exact rule of a held `session_rule_rm_a` request from `app`; returns the rule.
async fn grant_rm_a(app: &mut Conn, fake: &Fake, wire: &ApprovalRequestWire) -> SessionRuleWire {
    app.answer(
        &wire.request_id,
        allow_session_of(wire, CandidateKind::Exact),
        "win-grant",
    )
    .await;
    fake.wait_responses(1).await;
    let (_, mut rules) = app.next_rules().await;
    assert_eq!(rules.len(), 1);
    rules.remove(0)
}

// Fails on the old code: no `allow_session` option, candidates always `[]`.
#[test]
fn a_held_rm_is_offered_allow_session_with_two_candidates_on_the_wire_and_other_tools_are_not() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (_fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;

        let frame = app.request_frame(&wire.request_id);
        let options: Vec<&str> = frame["request"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o.as_str().unwrap())
            .collect();
        for usual in ["allow_once", "deny", "deny_and_stop", "deny_with_note"] {
            assert!(options.contains(&usual), "{options:?}");
        }
        assert!(options.contains(&"allow_session"), "{options:?}");
        let candidates = frame["request"]["session_rule_candidates"]
            .as_array()
            .unwrap();
        let kinds: Vec<&str> = candidates
            .iter()
            .map(|c| c["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["exact", "path_prefix"]);
        for c in candidates {
            assert!(!c["id"].as_str().unwrap().is_empty());
            assert!(!c["summary"].as_str().unwrap().is_empty());
            assert_eq!(
                c["overrides"], "Bash(rm:*)",
                "the user's ask rule it overrides"
            );
        }
        assert_eq!(
            candidates[0]["rule_text"],
            "Bash(rm -rf ~/Library/Caches/a)"
        );
        assert_eq!(
            candidates[1]["rule_text"],
            "Bash(rm -rf ~/Library/Caches/:*)"
        );
        app.deny(&wire.request_id, "w").await;

        // Not offered: a compound command, an Edit, an MCP tool.
        for (cue, tool_use_id) in [
            ("FIXTURE:compound", "toolu_compound_0"),
            ("FIXTURE:edit", "toolu_edit_0"),
            ("FIXTURE:mcp", "toolu_mcp_0"),
        ] {
            rig.say("cody-1", cue);
            let other = app.next_request().await;
            assert_eq!(other.tool_use_id, tool_use_id, "{cue}");
            let frame = app.request_frame(&other.request_id);
            let options = frame["request"]["options"].as_array().unwrap();
            assert!(
                !options.iter().any(|o| o == "allow_session"),
                "{cue}: {options:?}"
            );
            assert_eq!(
                frame["request"]["session_rule_candidates"],
                json!([]),
                "{cue}"
            );
            app.deny(&other.request_id, "w").await;
        }
    });
}

// Fails on the old code (no allow_session, so the second request is a card) and if the CLI is
// ever sent anything but the plain allow.
#[test]
fn allow_session_tells_the_cli_allow_and_the_next_matching_request_is_allowed_without_a_card() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        let input = fixture("session_rule_rm_a")["requests"][0]["request"]["input"].clone();
        let c = wire
            .session_rule_candidates
            .iter()
            .find(|c| c.kind == CandidateKind::Exact)
            .unwrap()
            .clone();

        app.answer(
            &wire.request_id,
            allow_session_of(&wire, CandidateKind::Exact),
            "win-1",
        )
        .await;

        let responses = fake.wait_responses(1).await;
        assert_eq!(
            responses[0]["response"],
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": cli_request_id(&responses[0]),
                    "response": { "behavior": "allow", "updatedInput": input }
                }
            }),
            "exactly the plain allow, no permission update"
        );
        assert_eq!(
            app.next_resolved().await,
            (
                wire.request_id.clone(),
                "allowed_for_session".to_owned(),
                Some("win-1".to_owned())
            )
        );
        let (tag, rules) = app.next_rules().await;
        assert_eq!(tag, "cody-1");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].rule_text, c.rule_text);
        assert_eq!(rules[0].uses, 0);

        // The same command again: the CLI is told allow, nobody is asked.
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        let responses = fake.wait_responses(2).await;
        assert_eq!(
            responses[1]["response"]["response"]["response"],
            json!({ "behavior": "allow", "updatedInput": input })
        );
        let (request_id, outcome, by_window) = app.next_resolved().await;
        assert_eq!(
            (outcome.as_str(), by_window),
            ("allowed_by_session_rule", None)
        );
        let (_, rules) = app.next_rules().await;
        assert_eq!((rules.len(), rules[0].uses), (1, 1), "one more use");
        let s = rig.sentinel();
        app.through(&s).await;
        assert_eq!(
            app.all().iter().filter(|m| is_request(m)).count(),
            1,
            "the second request never became a card"
        );
        assert!(rig.broker.snapshot().is_empty());
        let second = app.resolved_frames().remove(1);
        assert_eq!(second["tool_use_id"], "toolu_session_rule_rm_a_0");
        assert_eq!(second["request_id"], request_id.as_str());
        let audit = wait_until("both outcomes", || {
            let o = rig.outcomes();
            (o.len() >= 2).then_some(o)
        })
        .await;
        let names: Vec<&str> = audit.iter().map(outcome_name).collect();
        assert_eq!(names, ["allowed_for_session", "allowed_by_session_rule"]);
        fake.assert_no_updated_permissions();
    });
}

// Fails if any peer but the verified app with its nonce, or any answer that does not name one of
// this request's candidates, can create a rule.
#[test]
fn only_a_valid_allow_session_from_the_operator_app_creates_a_rule() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        let nonce = app.nonce.clone().unwrap();
        let good = allow_session_of(&wire, CandidateKind::Exact);

        agent
            .send(&approval_answer(
                &wire.request_id,
                good.clone(),
                "w",
                Some(&nonce),
            ))
            .await;
        tcp.send(&approval_answer(
            &wire.request_id,
            good.clone(),
            "w",
            Some(&nonce),
        ))
        .await;
        app.send(&approval_answer(&wire.request_id, good.clone(), "w", None))
            .await;
        app.send(&approval_answer(
            &wire.request_id,
            good.clone(),
            "w",
            Some("wrong"),
        ))
        .await;
        let exact = wire.session_rule_candidates[0].clone();
        app.answer(
            &wire.request_id,
            allow_session_with("not-an-id", &exact.rule_text),
            "w",
        )
        .await;
        app.answer(
            &wire.request_id,
            allow_session_with(&exact.id, "Bash(rm:*)"),
            "w",
        )
        .await;
        app.answer(
            &wire.request_id,
            ApprovalDecision {
                kind: DecisionKind::AllowSession,
                note: None,
                answers: None,
                candidate_id: None,
                rule_text: None,
                scope: None,
            },
            "w",
        )
        .await;

        assert_eq!(agent.next_refused().await.1, AnswerRefusal::NotOperatorApp);
        tcp.next("a refusal", is_secure_connection_refusal).await;
        assert_eq!(
            refused_codes(&mut app, 5).await,
            [
                "invalid_rule",
                "invalid_rule",
                "invalid_rule",
                "not_operator_app",
                "not_operator_app"
            ]
        );
        settle().await;
        fake.assert_no_control_responses();
        assert_eq!(rig.broker.snapshot().len(), 1, "still held");
        app.sync().await;
        assert!(!app.saw(is_resolved));
        assert!(!app.saw(is_session_rules), "no rule was created");
        let mut codes: Vec<String> = rig
            .wait_refusals(7)
            .await
            .iter()
            .map(|e| refusal_code(e).to_owned())
            .collect();
        codes.sort();
        assert_eq!(
            codes,
            [
                "invalid_rule",
                "invalid_rule",
                "invalid_rule",
                "not_operator_app",
                "not_operator_app",
                "not_operator_app",
                "requires_secure_connection"
            ],
            "every refusal was logged"
        );

        // Proof that nothing was created: the same command, once denied, is a card again.
        app.deny(&wire.request_id, "w").await;
        fake.wait_responses(1).await;
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        let again = app.next_request().await;
        app.allow(&again.request_id, "w").await;
        fake.wait_responses(2).await;
        settle().await;
        let raw = fake.raw_stdin();
        assert_eq!(raw.matches("\"behavior\":\"allow\"").count(), 1, "{raw}");
        let outcomes = rig.outcomes();
        let names: Vec<&str> = outcomes.iter().map(outcome_name).collect();
        assert_eq!(names, ["denied", "allowed_once"]);
        fake.assert_no_updated_permissions();
    });
}

// Fails if an allow_session for a request whose session ended is accepted or leaves a rule.
#[test]
fn allow_session_for_a_stopped_session_is_refused_already_resolved_and_creates_no_rule() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.send(&ClientMsg::SessionControl {
            tag: "cody-1".into(),
            action: SessionAction::Stop,
        })
        .await;
        assert_eq!(app.next_resolved().await.1, "cancelled");

        app.answer(
            &wire.request_id,
            allow_session_of(&wire, CandidateKind::Exact),
            "late",
        )
        .await;

        let (_, code, outcome) = app.next_refused().await;
        assert_eq!(
            (code, outcome.as_deref()),
            (AnswerRefusal::AlreadyResolved, Some("cancelled"))
        );
        settle().await;
        fake.assert_no_control_responses();
        assert!(!app.saw(is_session_rules));
        assert!(rig.broker.session_rules_replay().is_empty());
    });
}

#[derive(Clone, Copy, Debug)]
enum End {
    Stop,
    Restart,
    NewSession,
    Exit,
}

/// Grant the rm_a rule, end the session's process in `end`, and check the rule went with it.
async fn a_rule_does_not_survive(mut rig: Rig, end: End) {
    use_tmp_home(&rig);
    let mut app = rig.app(true).await;
    let (fake, wire) = rig
        .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
        .await;
    let rule = grant_rm_a(&mut app, &fake, &wire).await;
    match end {
        End::Stop => {
            app.send(&ClientMsg::SessionControl {
                tag: "cody-1".into(),
                action: SessionAction::Stop,
            })
            .await
        }
        End::Restart => {
            app.send(&ClientMsg::SessionControl {
                tag: "cody-1".into(),
                action: SessionAction::Restart,
            })
            .await
        }
        End::NewSession => {
            app.send(&ClientMsg::SessionControl {
                tag: "cody-1".into(),
                action: SessionAction::NewSession,
            })
            .await
        }
        End::Exit => rig.say("cody-1", "DIE_MIDTURN"),
    }

    let (tag, rules) = app.next_rules().await;
    assert_eq!(
        (tag.as_str(), rules.len()),
        ("cody-1", 0),
        "{end:?}: the app is told the list is empty"
    );
    let revoked = wait_until("the revoke entry", || {
        rig.audit()
            .into_iter()
            .find(|e| matches!(e.event, Event::SessionRuleRevoked { .. }))
    })
    .await;
    match &revoked.event {
        Event::SessionRuleRevoked { rule: body } => {
            assert_eq!(body["reason"], "session_ended", "{end:?}");
            assert_eq!(body["id"], rule.id.as_str(), "{end:?}");
        }
        other => panic!("{other:?}"),
    }
    assert!(rig.broker.session_rules_replay().is_empty(), "{end:?}");

    // The same command in the focus's next process is a card.
    let next_fake = match end {
        End::Restart => None,
        _ => Some(rig.spawn("cody-1")),
    };
    rig.say("cody-1", "FIXTURE:session_rule_rm_a");
    let again = app.next_request().await;
    assert_eq!(again.tool_use_id, "toolu_session_rule_rm_a_0", "{end:?}");
    settle().await;
    match &next_fake {
        Some(f) => f.assert_no_control_responses(),
        None => assert_eq!(fake.responses().len(), 1, "no second allow"),
    }
    assert_eq!(rig.broker.snapshot().len(), 1, "{end:?}: held for a human");
    fake.assert_no_updated_permissions();
}

// R4. Fails if stopping the session leaves its rule.
#[test]
fn a_rule_does_not_survive_a_stop() {
    run(GUARDED, |rig| a_rule_does_not_survive(rig, End::Stop));
}

// R4. Fails if a restart keeps the rule for the new process.
#[test]
fn a_rule_does_not_survive_a_restart() {
    run(GUARDED, |rig| a_rule_does_not_survive(rig, End::Restart));
}

// R4. Fails if Clear Context keeps the rule.
#[test]
fn a_rule_does_not_survive_a_new_session_clear_context() {
    run(GUARDED, |rig| a_rule_does_not_survive(rig, End::NewSession));
}

// R4. Fails if the process dying on its own keeps the rule.
#[test]
fn a_rule_does_not_survive_the_process_exiting() {
    run(GUARDED, |rig| a_rule_does_not_survive(rig, End::Exit));
}

// R6. Fails if anyone but the verified app with its nonce can revoke, if a refusal is not logged,
// or if a valid revoke does not remove the rule at once and tell the app.
#[test]
fn only_the_operator_app_with_its_nonce_revokes_a_rule_and_the_next_request_is_a_card() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let mut other_app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        let rule = grant_rm_a(&mut app, &fake, &wire).await;
        other_app.next_rules().await;
        let nonce = app.nonce.clone().unwrap();

        agent
            .send(&revoke_msg("cody-1", &rule.id, Some(&nonce)))
            .await;
        agent.next("a refusal", is_not_operator_error).await;
        tcp.send(&revoke_msg("cody-1", &rule.id, Some(&nonce)))
            .await;
        tcp.next("a refusal", is_secure_connection_refusal).await;
        app.send(&revoke_msg("cody-1", &rule.id, None)).await;
        app.send(&revoke_msg("cody-1", &rule.id, Some("wrong")))
            .await;
        app.next("a refusal", is_not_operator_error).await;
        app.next("a refusal", is_not_operator_error).await;
        let refusals = rig.wait_refusals(4).await;
        let mut codes: Vec<(&str, Option<&str>)> = refusals
            .iter()
            .map(|e| (refusal_code(e), refusal_control(e)))
            .collect();
        codes.sort();
        assert_eq!(
            codes,
            [
                ("not_operator_app", Some("revoke_session_rule")),
                ("not_operator_app", Some("revoke_session_rule")),
                ("not_operator_app", Some("revoke_session_rule")),
                ("requires_secure_connection", Some("revoke_session_rule"))
            ]
        );
        assert_eq!(
            entry_peer(
                refusals
                    .iter()
                    .find(|e| refusal_code(e) == "requires_secure_connection")
                    .unwrap()
            )["trust"],
            "tcp"
        );
        settle().await;
        match rig.broker.session_rules_frame("cody-1") {
            ServerMsg::ApprovalSessionRules { rules, .. } => {
                assert_eq!(rules, vec![rule.clone()], "no refused revoke removed it")
            }
            other => panic!("{other:?}"),
        }

        // An unknown rule changes nothing and the asker alone is told what is true now.
        app.send(&revoke_msg("cody-1", "no-such-rule", Some(&nonce)))
            .await;
        let (tag, rules) = app.next_rules().await;
        assert_eq!(
            (tag.as_str(), rules.clone()),
            ("cody-1", vec![rule.clone()])
        );
        let s = rig.sentinel();
        other_app.through(&s).await;
        assert_eq!(
            other_app.rule_frames().len(),
            1,
            "only the grant's list: the unknown revoke's answer went to the asker alone"
        );
        assert!(rig
            .audit()
            .iter()
            .all(|e| !matches!(e.event, Event::SessionRuleRevoked { .. })));

        // The real revoke: at once, logged, broadcast, and the next request is a card.
        app.send(&revoke_msg("cody-1", &rule.id, Some(&nonce)))
            .await;
        let (_, rules) = app.next_rules().await;
        assert!(rules.is_empty());
        let (_, rules) = other_app.next_rules().await;
        assert!(rules.is_empty(), "every app is told");
        let revoked = wait_until("the revoke entry", || {
            rig.audit()
                .into_iter()
                .find(|e| matches!(e.event, Event::SessionRuleRevoked { .. }))
        })
        .await;
        match &revoked.event {
            Event::SessionRuleRevoked { rule: body } => {
                assert_eq!(body["reason"], "user");
                assert_eq!(body["id"], rule.id.as_str());
            }
            other => panic!("{other:?}"),
        }
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        let again = app.next_request().await;
        assert_eq!(again.tool_use_id, "toolu_session_rule_rm_a_0");
        settle().await;
        assert_eq!(fake.responses().len(), 1, "only the grant's allow");
        fake.assert_no_updated_permissions();
    });
}

// R7. Fails if a network peer ever receives a rule list (it names commands and paths).
#[test]
fn a_tcp_peer_subscribed_to_everything_never_receives_a_session_rules_frame() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let mut tcp_all = rig.tcp(ALL_TOPICS.to_vec()).await;
        let mut tcp_none = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        let rule = grant_rm_a(&mut app, &fake, &wire).await;
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        fake.wait_responses(2).await;
        app.next_rules().await;
        let nonce = app.nonce.clone().unwrap();
        app.send(&revoke_msg("cody-1", &rule.id, Some(&nonce)))
            .await;
        app.next_rules().await;
        let s = rig.sentinel();
        app.through(&s).await;

        for (who, c) in [("every topic", &mut tcp_all), ("no topics", &mut tcp_none)] {
            c.through(&s).await;
            assert!(!c.saw(is_session_rules), "{who}: {:?}", c.all());
            for raw in &c.raw {
                let text = String::from_utf8_lossy(raw);
                for needle in [
                    "approval_session_rules",
                    "Library/Caches",
                    "rule_text",
                    "rm -rf",
                ] {
                    assert!(!text.contains(needle), "{who}: {text} leaks {needle:?}");
                }
            }
        }
    });
}

// R7. Fails if the rule lists are not replayed (one frame per focus that has rules) to a
// connection that starts rendering approvals, at connect or by resubscribing.
#[test]
fn session_rules_are_replayed_once_per_focus_to_a_connection_that_renders_approvals() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (f1, w1) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        grant_rm_a(&mut app, &f1, &w1).await;
        let (f2, w2) = rig
            .held(&mut app, "cody-2", "FIXTURE:session_rule_rm_b")
            .await;
        app.answer(
            &w2.request_id,
            allow_session_of(&w2, CandidateKind::Exact),
            "w",
        )
        .await;
        f2.wait_responses(1).await;
        app.next_rules().await;
        let _f3 = rig.spawn("cody-3"); // a focus without rules

        // At connect.
        let fresh = rig.app(true).await;
        let replay: Vec<(String, Vec<String>)> = fresh
            .connect_frames
            .iter()
            .filter_map(|m| match m {
                ServerMsg::ApprovalSessionRules { tag, rules } => Some((
                    tag.clone(),
                    rules.iter().map(|r| r.rule_text.clone()).collect(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            replay,
            [
                (
                    "cody-1".to_owned(),
                    vec!["Bash(rm -rf ~/Library/Caches/a)".to_owned()]
                ),
                (
                    "cody-2".to_owned(),
                    vec!["Bash(rm -rf ~/Library/Caches/b)".to_owned()]
                ),
            ],
            "one frame per focus with rules, none for cody-3"
        );

        // A connection that does not render approvals gets none; resubscribing makes it a presenter.
        let mut quiet = rig.app(false).await;
        assert!(!quiet.connect_frames.iter().any(is_session_rules));
        quiet
            .send(&ClientMsg::Subscribe {
                topics: vec![Topic::Decision],
                renders_decisions: false,
                renders_approvals: true,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            })
            .await;
        quiet.next("the snapshot", is_snapshot).await;
        let (a, _) = quiet.next_rules().await;
        let (b, _) = quiet.next_rules().await;
        assert_eq!((a.as_str(), b.as_str()), ("cody-1", "cody-2"));
        quiet.sync().await;
        assert_eq!(quiet.rule_frames().len(), 2, "no more than one per focus");
    });
}

// R3 over the real daemon. Fails if a path-prefix rule also covers another prefix, an extra flag,
// a compound command or another agent, or if it fails to cover another path inside its prefix.
#[test]
fn a_path_prefix_rule_over_the_wire_allows_a_sibling_path_and_leaves_every_other_request_a_card() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.answer(
            &wire.request_id,
            allow_session_of(&wire, CandidateKind::PathPrefix),
            "w",
        )
        .await;
        fake.wait_responses(1).await;
        let (_, rules) = app.next_rules().await;
        assert_eq!(rules[0].rule_text, "Bash(rm -rf ~/Library/Caches/:*)");

        // A sibling path inside the prefix: allowed without a card.
        rig.say("cody-1", "FIXTURE:session_rule_rm_b");
        let responses = fake.wait_responses(2).await;
        assert_eq!(
            responses[1]["response"]["response"]["response"]["behavior"],
            "allow"
        );
        assert_eq!(
            responses[1]["response"]["response"]["response"]["updatedInput"],
            fixture("session_rule_rm_b")["requests"][0]["request"]["input"]
        );
        assert_eq!(app.next_resolved().await.1, "allowed_for_session");
        assert_eq!(app.next_resolved().await.1, "allowed_by_session_rule");

        // Everything else is a card: another prefix, an extra flag, a compound command, a sub-agent.
        for (cue, tool_use_id) in [
            ("session_rule_rm_other", "toolu_session_rule_rm_other_0"),
            ("session_rule_rm_flag", "toolu_session_rule_rm_flag_0"),
            (
                "session_rule_rm_compound",
                "toolu_session_rule_rm_compound_0",
            ),
            (
                "session_rule_rm_a_subagent",
                "toolu_session_rule_rm_a_sub_0",
            ),
        ] {
            rig.say("cody-1", &format!("FIXTURE:{cue}"));
            let card = app.next_request().await;
            assert_eq!(card.tool_use_id, tool_use_id, "{cue}");
            app.deny(&card.request_id, "w").await;
            app.next_resolved().await;
        }
        settle().await;
        let allows = fake
            .responses()
            .iter()
            .filter(|l| l["response"]["response"]["response"]["behavior"] == "allow")
            .count();
        assert_eq!(allows, 2, "the grant and the one covered request only");
        fake.assert_no_updated_permissions();
    });
}

// ── AP5: the Approvals log is read-only and operator-only ─────────────────────────────────────

fn log_query_msg(nonce: Option<&str>) -> ClientMsg {
    ClientMsg::ApprovalsLogQuery {
        tag: None,
        outcome: None,
        since_ms: None,
        limit: 50,
        cursor: None,
        request_id: None,
        operator_nonce: nonce.map(str::to_owned),
    }
}

fn is_log_page(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalsLogPage { .. })
}

fn is_log_refused_with(code: &'static str) -> impl Fn(&ServerMsg) -> bool {
    move |m| matches!(m, ServerMsg::ApprovalsLogRefused { code: c, .. } if c == code)
}

// Fails if anyone but the verified app with its nonce can read the log, or if the app cannot.
#[test]
fn only_the_operator_app_with_its_nonce_reads_the_approvals_log() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (_fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.deny(&wire.request_id, "w").await;
        app.next_resolved().await;
        let nonce = app.nonce.clone().unwrap();

        // A local process that is not the app, and a TCP peer.
        agent.send(&log_query_msg(Some(&nonce))).await;
        agent
            .next("a refusal", is_log_refused_with("not_operator_app"))
            .await;
        agent
            .send(&ClientMsg::ApprovalsLogEntry {
                id: wire.request_id.clone(),
                ts_ms: None,
                operator_nonce: Some(nonce.clone()),
            })
            .await;
        agent
            .next("a refusal", is_log_refused_with("not_operator_app"))
            .await;
        tcp.send(&log_query_msg(Some(&nonce))).await;
        tcp.next("a refusal", |m| matches!(m, ServerMsg::Error { .. }))
            .await;
        // The app without, or with a wrong, nonce.
        app.send(&log_query_msg(None)).await;
        app.next("a refusal", is_log_refused_with("not_operator_app"))
            .await;
        app.send(&log_query_msg(Some("wrong"))).await;
        app.next("a refusal", is_log_refused_with("not_operator_app"))
            .await;

        // The app with its nonce reads the merged row (the outcome is written a moment later).
        let mut row = None;
        for _ in 0..200 {
            app.send(&log_query_msg(Some(&nonce))).await;
            if let ServerMsg::ApprovalsLogPage { rows, .. } =
                app.next("a log page", is_log_page).await
            {
                if let Some(r) = rows.into_iter().find(|r| r.row.outcome.is_some()) {
                    row = Some(r);
                    break;
                }
            }
            settle().await;
        }
        let row = row.expect("a row with its outcome");
        assert_eq!(row.row.tag.as_deref(), Some("cody-1"));
        assert_eq!(row.row.tool_name.as_deref(), Some("Bash"));
        assert_eq!(row.row.outcome.as_deref(), Some("denied"));
        assert!(!row.sensitive);

        app.send(&ClientMsg::ApprovalsLogEntry {
            id: wire.request_id.clone(),
            ts_ms: None,
            operator_nonce: Some(nonce.clone()),
        })
        .await;
        match app
            .next("a detail", |m| {
                matches!(m, ServerMsg::ApprovalsLogDetail { .. })
            })
            .await
        {
            ServerMsg::ApprovalsLogDetail {
                detail: Some(d), ..
            } => {
                assert_eq!(d.detail.input.unwrap(), wire.input);
            }
            other => panic!("{other:?}"),
        }

        // A bad cursor is refused, not a panic.
        app.send(&ClientMsg::ApprovalsLogQuery {
            tag: None,
            outcome: None,
            since_ms: None,
            limit: 5,
            cursor: Some("not a cursor".into()),
            request_id: None,
            operator_nonce: Some(nonce),
        })
        .await;
        app.next("a refusal", is_log_refused_with("bad_cursor"))
            .await;
    });
}

fn log_query_with(nonce: &str, request_id: Option<&str>, since_ms: Option<i64>) -> ClientMsg {
    ClientMsg::ApprovalsLogQuery {
        tag: None,
        outcome: None,
        since_ms,
        limit: 50,
        cursor: None,
        request_id: request_id.map(str::to_owned),
        operator_nonce: Some(nonce.to_owned()),
    }
}

// Fails if a page does not name the query it answers (the app drops a page that names another),
// if a query without an id gets one made up, or if a `since_ms` the clock cannot hold is read as
// "no filter" instead of a bad request.
#[test]
fn a_log_page_echoes_its_querys_request_id_and_an_unrepresentable_since_is_a_bad_request() {
    run(GUARDED, |rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let nonce = app.nonce.clone().unwrap();

        app.send(&log_query_with(&nonce, Some("log-7"), None)).await;
        match app.next("a log page", is_log_page).await {
            ServerMsg::ApprovalsLogPage { request_id, .. } => {
                assert_eq!(request_id.as_deref(), Some("log-7"));
            }
            other => panic!("{other:?}"),
        }
        app.send(&log_query_with(&nonce, Some("log-8"), Some(0)))
            .await;
        match app.next("a log page", is_log_page).await {
            ServerMsg::ApprovalsLogPage { request_id, .. } => {
                assert_eq!(
                    request_id.as_deref(),
                    Some("log-8"),
                    "a real since still reads"
                );
            }
            other => panic!("{other:?}"),
        }
        app.send(&log_query_with(&nonce, None, None)).await;
        match app.next("a log page", is_log_page).await {
            ServerMsg::ApprovalsLogPage { request_id, .. } => {
                assert_eq!(request_id, None, "no id asked, none answered");
            }
            other => panic!("{other:?}"),
        }

        for since in [i64::MAX, i64::MIN] {
            app.send(&log_query_with(&nonce, Some("log-9"), Some(since)))
                .await;
            app.next("a refusal", is_log_refused_with("bad_request"))
                .await;
        }
        // The connection is still good afterwards.
        app.send(&log_query_with(&nonce, Some("log-10"), None))
            .await;
        app.next("a log page", is_log_page).await;
    });
}

// Fails if a refusal does not name the query it answers: the app drops a refusal whose id does
// not match its query, so an unnamed `bad_cursor` or `not_operator_app` would read as a timeout.
#[test]
fn every_log_query_refusal_echoes_the_querys_request_id() {
    run(GUARDED, |rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let nonce = app.nonce.clone().unwrap();

        let refused_id = |m: ServerMsg| match m {
            ServerMsg::ApprovalsLogRefused { request_id, .. } => request_id,
            other => panic!("{other:?}"),
        };

        app.send(&ClientMsg::ApprovalsLogQuery {
            tag: None,
            outcome: None,
            since_ms: None,
            limit: 50,
            cursor: Some("not a cursor".into()),
            request_id: Some("log-c".into()),
            operator_nonce: Some(nonce.clone()),
        })
        .await;
        let m = app
            .next("a bad cursor", is_log_refused_with("bad_cursor"))
            .await;
        assert_eq!(refused_id(m).as_deref(), Some("log-c"));

        agent
            .send(&log_query_with(&nonce, Some("log-n"), None))
            .await;
        let m = agent
            .next("not the app", is_log_refused_with("not_operator_app"))
            .await;
        assert_eq!(refused_id(m).as_deref(), Some("log-n"));

        app.send(&ClientMsg::ApprovalsLogQuery {
            tag: None,
            outcome: None,
            since_ms: None,
            limit: 50,
            cursor: None,
            request_id: Some("log-w".into()),
            operator_nonce: Some("wrong".into()),
        })
        .await;
        let m = app
            .next("a wrong nonce", is_log_refused_with("not_operator_app"))
            .await;
        assert_eq!(refused_id(m).as_deref(), Some("log-w"));
    });
}

// Fails if the row time sent with an entry request is ignored: an entry far from the hinted time
// must not be found (only the days around it are read), and the right hint, or none, finds it.
#[test]
fn a_log_entry_request_with_a_row_time_reads_only_the_days_around_it() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home(&rig);
        let mut app = rig.app(true).await;
        let (_fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.deny(&wire.request_id, "w").await;
        app.next_resolved().await;
        let nonce = app.nonce.clone().unwrap();

        // The entry is in the log once a page has the row.
        let mut found = false;
        for _ in 0..200 {
            app.send(&log_query_with(&nonce, None, None)).await;
            if let ServerMsg::ApprovalsLogPage { rows, .. } =
                app.next("a log page", is_log_page).await
            {
                if rows
                    .iter()
                    .any(|r| r.row.request_id.as_deref() == Some(wire.request_id.as_str()))
                {
                    found = true;
                    break;
                }
            }
            settle().await;
        }
        assert!(found, "the request is in the log");

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let day_ms = 24 * 60 * 60 * 1000;
        for (hint, should_find) in [
            (None, true),
            (Some(now_ms), true),
            (Some(now_ms - 10 * day_ms), false),
            (Some(now_ms + 10 * day_ms), false),
        ] {
            app.send(&ClientMsg::ApprovalsLogEntry {
                id: wire.request_id.clone(),
                ts_ms: hint,
                operator_nonce: Some(nonce.clone()),
            })
            .await;
            match app
                .next("a detail", |m| {
                    matches!(m, ServerMsg::ApprovalsLogDetail { .. })
                })
                .await
            {
                ServerMsg::ApprovalsLogDetail { detail, .. } => {
                    assert_eq!(detail.is_some(), should_find, "hint {hint:?}");
                }
                other => panic!("{other:?}"),
            }
        }
    });
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. AP6: "Always allow…" rules, over the sockets
//
// The broker-level matrix is in `tests/approvals_persisted_rules.rs`; these prove the same
// behaviour through the real daemon, the fake CLI and every kind of peer, and pin the wire forms.
// ═════════════════════════════════════════════════════════════════════════════

fn is_persisted_rules(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ApprovalRules { .. })
}

fn is_quarantine_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::ApprovalRules {
            quarantined: Some(_),
            ..
        }
    )
}

/// The daemon's rules file in this rig, and its hash file.
fn rules_file(rig: &Rig) -> PathBuf {
    rig.tmp.path().join("approvals/rules.json")
}

/// `~/` means the test's own home and the persisted rules are loaded, as `nostromd` does at start.
fn use_tmp_home_and_rules(rig: &Rig) {
    use_tmp_home(rig);
    rig.broker.attach_rules_store().expect("the store attaches");
}

fn allow_always_of(
    wire: &ApprovalRequestWire,
    kind: CandidateKind,
    scope: Option<RuleScopeChoice>,
) -> ApprovalDecision {
    let c = wire
        .session_rule_candidates
        .iter()
        .find(|c| c.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} candidate: {:?}", wire.session_rule_candidates));
    ApprovalDecision {
        kind: DecisionKind::AllowAlways,
        note: None,
        answers: None,
        candidate_id: Some(c.id.clone()),
        rule_text: Some(c.rule_text.clone()),
        scope,
    }
}

fn remove_rule_msg(rule_id: &str, nonce: Option<&str>) -> ClientMsg {
    ClientMsg::ApprovalRemoveRule {
        rule_id: rule_id.into(),
        operator_nonce: nonce.map(str::to_owned),
    }
}

fn keep_rules_msg(file_sha256: &str, nonce: Option<&str>) -> ClientMsg {
    ClientMsg::ApprovalRulesKeep {
        file_sha256: file_sha256.into(),
        operator_nonce: nonce.map(str::to_owned),
    }
}

fn discard_rules_msg(nonce: Option<&str>) -> ClientMsg {
    ClientMsg::ApprovalRulesDiscard {
        operator_nonce: nonce.map(str::to_owned),
    }
}

type RulesFrame = (Vec<PersistedRuleWire>, Option<RulesQuarantineWire>, String);

impl Conn {
    /// The next `approval_rules` frame not handed out yet.
    async fn next_persisted_rules(&mut self) -> RulesFrame {
        match self.nth("approval_rules", is_persisted_rules).await {
            ServerMsg::ApprovalRules {
                rules,
                quarantined,
                path,
            } => (rules, quarantined, path),
            _ => unreachable!(),
        }
    }

    fn persisted_rules_frames(&mut self) -> Vec<RulesFrame> {
        self.all()
            .iter()
            .filter_map(|m| match m {
                ServerMsg::ApprovalRules {
                    rules,
                    quarantined,
                    path,
                } => Some((rules.clone(), quarantined.clone(), path.clone())),
                _ => None,
            })
            .collect()
    }

    /// The next refusal frame, in full (`reason` too).
    async fn next_refusal_frame(&mut self) -> (AnswerRefusal, Option<String>) {
        match self.nth("approval_answer_refused", is_answer_refused).await {
            ServerMsg::ApprovalAnswerRefused { code, reason, .. } => (code, reason),
            _ => unreachable!(),
        }
    }
}

/// Edit the rules file behind the daemon's back and let it notice (the watcher's job).
fn tamper_with_rules_file(rig: &Rig) {
    let mut file: Value = serde_json::from_slice(&std::fs::read(rules_file(rig)).unwrap()).unwrap();
    file["rules"][0]["created_by_window"] = json!("edited-by-hand");
    // Replaced in one step (write beside it, then rename over it). `std::fs::write` truncates
    // first, and the daemon's directory watcher, which runs on its own thread, can read the empty
    // file in between and quarantine *that*: a review of zero rules, not of the edited file.
    let path = rules_file(rig);
    let staging = path.with_file_name("rules.json.edited");
    std::fs::write(&staging, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    std::fs::rename(&staging, &path).unwrap();
    rig.broker.rules_external_check();
}

// Over the real daemon: a card offers Always allow with the repository root, the app's answer
// writes the rule and tells the CLI allow, the app hears the list, and the next matching request is
// allowed with no card.
#[test]
fn allow_always_writes_a_rule_tells_the_cli_allow_and_the_next_matching_request_gets_no_card() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        assert!(wire.options.contains(&ApprovalOption::AllowAlways));
        let work = fake.work.to_string_lossy().into_owned();
        assert_eq!(wire.repo_root.as_deref(), Some(work.as_str()));
        assert!(
            !wire.repo_is_git,
            "the working folder is not a git repository"
        );
        let frame = app.request_frame(&wire.request_id);
        assert_eq!(frame["request"]["repo_root"], work.as_str());
        assert!(frame["request"].get("repo_is_git").is_none());
        assert!(frame["request"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o == "allow_always"));
        // On connect the app was told the (empty) list and where the file is.
        let (rules, quarantined, path) = app.next_persisted_rules().await;
        assert!((rules.is_empty(), quarantined.is_none()) == (true, true));
        assert_eq!(path, rules_file(&rig).to_string_lossy());

        app.answer(
            &wire.request_id,
            allow_always_of(
                &wire,
                CandidateKind::PathPrefix,
                Some(RuleScopeChoice::Repo),
            ),
            "win-always",
        )
        .await;

        let responses = fake.wait_responses(1).await;
        let body = &responses[0]["response"]["response"]["response"];
        assert_eq!(body["behavior"], "allow");
        assert_eq!(body["updatedInput"], wire.input);
        let (rules, _, _) = app.next_persisted_rules().await;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].rule_text, "Bash(rm -rf ~/Library/Caches/:*)");
        assert_eq!(rules[0].scope, RuleScopeChoice::Repo);
        assert_eq!(rules[0].root.as_deref(), Some(work.as_str()));
        assert_eq!(app.next_resolved().await.1, "allowed_always");
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(rules_file(&rig)).unwrap()).unwrap();
        assert_eq!(on_disk["rules"].as_array().unwrap().len(), 1);

        // The next matching request (same command again) is allowed by the rule: no card.
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        fake.wait_responses(2).await;
        assert_eq!(app.next_resolved().await.1, "allowed_by_your_rule");
        settle().await;
        let names: Vec<String> = rig
            .outcomes()
            .iter()
            .map(|e| outcome_name(e).to_owned())
            .collect();
        assert_eq!(names, ["allowed_always", "allowed_by_your_rule"]);
        assert_eq!(fake.responses().len(), 2);
        app.sync().await;
        let mut requests = 0;
        for m in app.all() {
            if is_request(m) {
                requests += 1;
            }
        }
        assert_eq!(requests, 1, "the second request never became a card");
        fake.assert_no_updated_permissions();
    });
}

// Each refusal carries its code (and the words for `rule_refused`), leaves the request held and
// writes nothing.
#[test]
fn a_refused_allow_always_tells_the_app_the_code_and_why_and_changes_nothing() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;

        // No scope: rule_refused, with words for the card.
        app.answer(
            &wire.request_id,
            allow_always_of(&wire, CandidateKind::Exact, None),
            "w",
        )
        .await;
        let (code, reason) = app.next_refusal_frame().await;
        assert_eq!(code, AnswerRefusal::RuleRefused);
        assert!(reason.is_some_and(|r| !r.is_empty()));
        // Edited text: invalid_rule.
        let mut edited =
            allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos));
        edited.rule_text = Some("Bash(rm:*)".into());
        app.answer(&wire.request_id, edited, "w").await;
        let (code, reason) = app.next_refusal_frame().await;
        assert_eq!((code, reason), (AnswerRefusal::InvalidRule, None));
        settle().await;
        fake.assert_no_control_responses();
        assert!(!rules_file(&rig).exists(), "nothing was written");
        assert_eq!(rig.broker.snapshot().len(), 1, "still held");

        // Quarantined: rules_quarantined.
        app.answer(
            &wire.request_id,
            allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos)),
            "w-ok",
        )
        .await;
        fake.wait_responses(1).await;
        assert_eq!(app.next_resolved().await.1, "allowed_always");
        tamper_with_rules_file(&rig);
        app.next("the quarantine", is_quarantine_frame).await;
        rig.say("cody-1", "FIXTURE:session_rule_rm_b");
        let held = app.next_request().await;
        let before = std::fs::read(rules_file(&rig)).unwrap();
        app.answer(
            &held.request_id,
            allow_always_of(&held, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos)),
            "w",
        )
        .await;
        let (code, _) = app.next_refusal_frame().await;
        assert_eq!(code, AnswerRefusal::RulesQuarantined);
        settle().await;
        assert_eq!(std::fs::read(rules_file(&rig)).unwrap(), before);
        assert_eq!(fake.responses().len(), 1, "only the first allow");
        let mut codes: Vec<String> = rig
            .wait_refusals(3)
            .await
            .iter()
            .map(|e| refusal_code(e).to_owned())
            .collect();
        codes.sort();
        assert_eq!(codes, ["invalid_rule", "rule_refused", "rules_quarantined"]);
    });
}

// FND-1: only the verified app with its nonce may create a rule. Everyone else changes nothing and
// leaves a refusal entry.
#[test]
fn only_the_operator_app_with_its_nonce_creates_a_persisted_rule() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        let always = allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos));

        agent.answer(&wire.request_id, always.clone(), "w").await;
        tcp.answer(&wire.request_id, always.clone(), "w").await;
        app.send(&approval_answer(
            &wire.request_id,
            always.clone(),
            "w",
            None,
        ))
        .await;
        app.send(&approval_answer(
            &wire.request_id,
            always,
            "w",
            Some("wrong"),
        ))
        .await;

        assert_eq!(agent.next_refused().await.1, AnswerRefusal::NotOperatorApp);
        tcp.next("a refusal", is_secure_connection_refusal).await;
        assert_eq!(
            refused_codes(&mut app, 2).await,
            ["not_operator_app", "not_operator_app"]
        );
        settle().await;
        fake.assert_no_control_responses();
        assert!(!rules_file(&rig).exists(), "no rule file");
        assert_eq!(rig.broker.snapshot().len(), 1, "still held");
        app.sync().await;
        assert!(!app.saw(is_resolved));
        assert_eq!(
            app.persisted_rules_frames().len(),
            1,
            "only the list sent on connect: nothing changed"
        );
        let mut codes: Vec<String> = rig
            .wait_refusals(4)
            .await
            .iter()
            .map(|e| refusal_code(e).to_owned())
            .collect();
        codes.sort();
        assert_eq!(
            codes,
            [
                "not_operator_app",
                "not_operator_app",
                "not_operator_app",
                "requires_secure_connection"
            ]
        );
        assert!(rig.audit().iter().all(|e| e.event.kind() != "rule_written"));
    });
}

/// Send `msg` from each peer that must be refused and check each was told no.
async fn refuse_from_every_wrong_peer(
    msg: impl Fn(Option<&str>) -> ClientMsg,
    app: &mut Conn,
    agent: &mut Conn,
    tcp: &mut Conn,
    nonce: &str,
) {
    agent.send(&msg(Some(nonce))).await;
    agent.next("a refusal", is_not_operator_error).await;
    tcp.send(&msg(Some(nonce))).await;
    tcp.next("a refusal", is_secure_connection_refusal).await;
    app.send(&msg(None)).await;
    app.send(&msg(Some("wrong"))).await;
    app.next("a refusal", is_not_operator_error).await;
    app.next("a refusal", is_not_operator_error).await;
}

fn control_and_code(e: &Entry) -> (String, String) {
    (
        refusal_control(e).unwrap_or("").to_owned(),
        refusal_code(e).to_owned(),
    )
}

#[test]
fn only_the_operator_app_with_its_nonce_removes_a_persisted_rule() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.answer(
            &wire.request_id,
            allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos)),
            "w",
        )
        .await;
        fake.wait_responses(1).await;
        app.next_persisted_rules().await; // on connect
        let (rules, _, _) = app.next_persisted_rules().await;
        let rule = rules[0].clone();
        let nonce = app.nonce.clone().unwrap();
        let before = std::fs::read(rules_file(&rig)).unwrap();

        refuse_from_every_wrong_peer(
            |n| remove_rule_msg(&rule.id, n),
            &mut app,
            &mut agent,
            &mut tcp,
            &nonce,
        )
        .await;

        let mut seen: Vec<(String, String)> = rig
            .wait_refusals(4)
            .await
            .iter()
            .map(control_and_code)
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            [
                ("remove_rule".to_owned(), "not_operator_app".to_owned()),
                ("remove_rule".to_owned(), "not_operator_app".to_owned()),
                ("remove_rule".to_owned(), "not_operator_app".to_owned()),
                (
                    "remove_rule".to_owned(),
                    "requires_secure_connection".to_owned()
                ),
            ]
        );
        let tcp_refusal = rig
            .refusals()
            .into_iter()
            .find(|e| refusal_code(e) == "requires_secure_connection")
            .unwrap();
        assert_eq!(entry_peer(&tcp_refusal)["trust"], "tcp");
        settle().await;
        assert_eq!(
            std::fs::read(rules_file(&rig)).unwrap(),
            before,
            "nothing was removed"
        );
        assert_eq!(rig.broker.rules_replay().len(), 1);
        match rig.broker.rules_frame() {
            ServerMsg::ApprovalRules { rules, .. } => assert_eq!(rules, vec![rule.clone()]),
            other => panic!("{other:?}"),
        }
        assert!(rig.audit().iter().all(|e| e.event.kind() != "rule_removed"));

        // An unknown rule from the app: refused, logged, nothing changes.
        app.send(&remove_rule_msg("no-such-rule", Some(&nonce)))
            .await;
        let refusals = rig.wait_refusals(5).await;
        assert!(refusals.iter().any(
            |e| refusal_control(e) == Some("remove_rule") && refusal_code(e) == "unknown_rule"
        ));
        assert_eq!(std::fs::read(rules_file(&rig)).unwrap(), before);
        let (still, _, _) = app.next_persisted_rules().await;
        assert_eq!(
            still,
            vec![rule.clone()],
            "the app is told what is true now"
        );

        // The app, with its nonce: removed, logged, broadcast, and the next request is a card.
        app.send(&remove_rule_msg(&rule.id, Some(&nonce))).await;
        let (rules, _, _) = app.next_persisted_rules().await;
        assert!(rules.is_empty());
        let removed = wait_until("the removal entry", || {
            rig.audit()
                .into_iter()
                .find(|e| matches!(e.event, Event::RuleRemoved { .. }))
        })
        .await;
        match &removed.event {
            Event::RuleRemoved { rule: body } => {
                assert_eq!(body["id"], rule.id.as_str());
                assert_eq!(body["reason"], "user");
            }
            other => panic!("{other:?}"),
        }
        rig.say("cody-1", "FIXTURE:session_rule_rm_a");
        let again = app.next_request().await;
        assert_eq!(again.tool_use_id, "toolu_session_rule_rm_a_0");
        settle().await;
        assert_eq!(fake.responses().len(), 1, "only the first allow");
    });
}

#[test]
fn only_the_operator_app_with_its_nonce_keeps_or_discards_a_quarantined_rules_file() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let mut agent = rig.agent(vec![Topic::Decision]).await;
        let mut tcp = rig.tcp(vec![]).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.answer(
            &wire.request_id,
            allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos)),
            "w",
        )
        .await;
        fake.wait_responses(1).await;
        let nonce = app.nonce.clone().unwrap();
        tamper_with_rules_file(&rig);
        // The frame that carries the review. The answer that created the rule broadcasts the list
        // after the CLI has its allow, so a frame built between the quarantine starting and its
        // review being read (the daemon's watcher, or the check in tamper_with_rules_file,
        // reads the file outside the store's lock) is a quarantine with no rules to review yet.
        // The review frame always follows it.
        let reviewed = match app
            .next("the quarantine with its review", |m| {
                matches!(m, ServerMsg::ApprovalRules { quarantined: Some(q), .. } if !q.rules_in_file.is_empty())
            })
            .await
        {
            ServerMsg::ApprovalRules {
                quarantined: Some(q),
                rules,
                ..
            } => {
                assert!(rules.is_empty(), "nothing is in force while quarantined");
                assert_eq!(q.rules_in_file.len(), 1);
                q.file_sha256
            }
            other => panic!("{other:?}"),
        };
        let before = std::fs::read(rules_file(&rig)).unwrap();

        refuse_from_every_wrong_peer(
            |n| keep_rules_msg(&reviewed, n),
            &mut app,
            &mut agent,
            &mut tcp,
            &nonce,
        )
        .await;
        refuse_from_every_wrong_peer(discard_rules_msg, &mut app, &mut agent, &mut tcp, &nonce)
            .await;

        let mut seen: Vec<(String, String)> = rig
            .wait_refusals(8)
            .await
            .iter()
            .map(control_and_code)
            .collect();
        seen.sort();
        let mut want = Vec::new();
        for control in ["discard_rules", "keep_rules"] {
            for code in [
                "not_operator_app",
                "not_operator_app",
                "not_operator_app",
                "requires_secure_connection",
            ] {
                want.push((control.to_owned(), code.to_owned()));
            }
        }
        assert_eq!(seen, want);
        settle().await;
        assert_eq!(
            std::fs::read(rules_file(&rig)).unwrap(),
            before,
            "the file is untouched"
        );
        assert!(rig.broker.rules_replay().iter().any(is_quarantine_frame));
        assert!(rig
            .audit()
            .iter()
            .all(|e| !matches!(e.event.kind(), "rules_kept" | "rules_discarded")));

        // The app: a stale hash is refused and logged; the reviewed one is kept.
        app.send(&keep_rules_msg("0000", Some(&nonce))).await;
        let refusals = rig.wait_refusals(9).await;
        assert!(refusals
            .iter()
            .any(|e| refusal_control(e) == Some("keep_rules")
                && refusal_code(e) == "rules_file_changed"));
        assert!(rig.broker.rules_replay().iter().any(is_quarantine_frame));
        app.send(&keep_rules_msg(&reviewed, Some(&nonce))).await;
        let frame = app
            .next("the list after Keep", |m| {
                matches!(m, ServerMsg::ApprovalRules { quarantined: None, rules, .. } if rules.len() == 1)
            })
            .await;
        assert!(matches!(frame, ServerMsg::ApprovalRules { .. }));
        wait_until("the rules_kept entry", || {
            rig.audit()
                .into_iter()
                .find(|e| e.event.kind() == "rules_kept")
        })
        .await;
        // Discard with nothing quarantined: refused, logged, nothing lost.
        app.send(&discard_rules_msg(Some(&nonce))).await;
        let refusals = rig.wait_refusals(10).await;
        assert!(refusals
            .iter()
            .any(|e| refusal_control(e) == Some("discard_rules")
                && refusal_code(e) == "rules_not_quarantined"));
        assert_eq!(
            rig.audit()
                .iter()
                .filter(|e| e.event.kind() == "rules_discarded")
                .count(),
            0
        );
        // Quarantine again and discard for real.
        tamper_with_rules_file(&rig);
        app.next("the second quarantine", is_quarantine_frame).await;
        app.send(&discard_rules_msg(Some(&nonce))).await;
        let frame = app
            .next("the list after Discard", |m| {
                matches!(m, ServerMsg::ApprovalRules { quarantined: None, rules, .. } if rules.is_empty())
            })
            .await;
        assert!(matches!(frame, ServerMsg::ApprovalRules { .. }));
        wait_until("the rules_discarded entry", || {
            rig.audit()
                .into_iter()
                .find(|e| e.event.kind() == "rules_discarded")
        })
        .await;
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(rules_file(&rig)).unwrap()).unwrap();
        assert_eq!(on_disk["rules"], json!([]));
    });
}

// A rule names commands and paths: no network peer, and no local process that is not the app, is ever
// sent the list, whatever it subscribed to or claims to render.
#[test]
fn a_tcp_peer_and_a_local_process_that_is_not_the_app_never_receive_an_approval_rules_frame() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let mut app = rig.app(true).await;
        let mut tcp_all = rig.tcp(ALL_TOPICS.to_vec()).await;
        let mut tcp_none = rig.tcp(vec![]).await;
        let mut agent = rig.agent(ALL_TOPICS.to_vec()).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.answer(
            &wire.request_id,
            allow_always_of(
                &wire,
                CandidateKind::PathPrefix,
                Some(RuleScopeChoice::Repo),
            ),
            "w",
        )
        .await;
        fake.wait_responses(1).await;
        let (rules, _, _) = {
            app.next_persisted_rules().await;
            app.next_persisted_rules().await
        };
        let nonce = app.nonce.clone().unwrap();
        // A change, a quarantine, a removal: every kind of rules frame has been broadcast.
        tamper_with_rules_file(&rig);
        app.next("the quarantine", is_quarantine_frame).await;
        app.send(&discard_rules_msg(Some(&nonce))).await;
        app.next("the list after Discard", |m| {
            matches!(
                m,
                ServerMsg::ApprovalRules {
                    quarantined: None,
                    ..
                }
            )
        })
        .await;
        assert_eq!(rules.len(), 1);
        let s = rig.sentinel();
        app.through(&s).await;

        for (who, c) in [
            ("tcp, every topic", &mut tcp_all),
            ("tcp, no topics", &mut tcp_none),
            ("a local process that is not the app", &mut agent),
        ] {
            c.through(&s).await;
            assert!(!c.saw(is_persisted_rules), "{who}: {:?}", c.all());
            for raw in &c.raw {
                let text = String::from_utf8_lossy(raw);
                for needle in [
                    "approval_rules",
                    "Library/Caches",
                    "rule_text",
                    "rm -rf",
                    "rules.json",
                    "file_sha256",
                ] {
                    assert!(!text.contains(needle), "{who}: {text} leaks {needle:?}");
                }
            }
        }
    });
}

// The list is replayed to a connection that starts rendering approvals, at connect or by
// resubscribing: also when it is empty, and always with where the file is.
#[test]
fn the_rules_list_is_replayed_to_a_connection_that_renders_approvals_even_when_empty() {
    run(GUARDED, |mut rig| async move {
        use_tmp_home_and_rules(&rig);
        let expected_path = rules_file(&rig).to_string_lossy().into_owned();

        // Empty.
        let fresh = rig.app(true).await;
        let replay: Vec<&ServerMsg> = fresh
            .connect_frames
            .iter()
            .filter(|m| is_persisted_rules(m))
            .collect();
        assert_eq!(replay.len(), 1, "{:?}", fresh.connect_frames);
        match replay[0] {
            ServerMsg::ApprovalRules {
                rules,
                quarantined,
                path,
            } => {
                assert!(rules.is_empty() && quarantined.is_none());
                assert_eq!(*path, expected_path);
            }
            other => panic!("{other:?}"),
        }

        // With a rule, and after a quarantine.
        let mut app = rig.app(true).await;
        let (fake, wire) = rig
            .held(&mut app, "cody-1", "FIXTURE:session_rule_rm_a")
            .await;
        app.answer(
            &wire.request_id,
            allow_always_of(&wire, CandidateKind::Exact, Some(RuleScopeChoice::AllRepos)),
            "w",
        )
        .await;
        fake.wait_responses(1).await;
        app.next_persisted_rules().await;
        app.next_persisted_rules().await;
        let with_rule = rig.app(true).await;
        let replay: Vec<&ServerMsg> = with_rule
            .connect_frames
            .iter()
            .filter(|m| is_persisted_rules(m))
            .collect();
        assert_eq!(replay.len(), 1);
        assert!(matches!(replay[0], ServerMsg::ApprovalRules { rules, .. } if rules.len() == 1));
        tamper_with_rules_file(&rig);
        let quarantined = rig.app(true).await;
        assert!(quarantined.connect_frames.iter().any(is_quarantine_frame));

        // A connection that does not render approvals gets none; resubscribing makes it a presenter.
        let mut quiet = rig.app(false).await;
        assert!(!quiet.connect_frames.iter().any(is_persisted_rules));
        quiet
            .send(&ClientMsg::Subscribe {
                topics: vec![Topic::Decision],
                renders_decisions: false,
                renders_approvals: true,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            })
            .await;
        quiet.next("the snapshot", is_snapshot).await;
        let (rules, quarantine, path) = quiet.next_persisted_rules().await;
        assert!(rules.is_empty(), "nothing is in force while quarantined");
        assert!(quarantine.is_some());
        assert_eq!(path, expected_path);
        quiet.sync().await;
        assert_eq!(quiet.persisted_rules_frames().len(), 1, "once");
    });
}

// ── golden wire forms ─────────────────────────────────────────────────────────

#[track_caller]
fn golden_client(msg: ClientMsg, expected: &str) {
    assert_eq!(serde_json::to_string(&msg).unwrap(), expected);
    let back: ClientMsg = serde_json::from_str(expected).expect("the golden form decodes");
    assert_eq!(serde_json::to_string(&back).unwrap(), expected);
}

#[track_caller]
fn golden_server(msg: ServerMsg, expected: &str) {
    assert_eq!(serde_json::to_string(&msg).unwrap(), expected);
    let back: ServerMsg = serde_json::from_str(expected).expect("the golden form decodes");
    assert_eq!(serde_json::to_string(&back).unwrap(), expected);
}

fn golden_rule(active: bool) -> PersistedRuleWire {
    PersistedRuleWire {
        id: "r1".into(),
        rule_text: "Bash(rm -rf ~/Library/Caches/:*)".into(),
        summary: "s".into(),
        kind: CandidateKind::PathPrefix,
        scope: RuleScopeChoice::Repo,
        root: Some("/work/proj".into()),
        created_at_ms: 1_760_000_000_000,
        created_from_request_id: "req-1".into(),
        uses: 2,
        active,
        inactive_reason: (!active).then(|| "no_longer_offered".to_owned()),
    }
}

const GOLDEN_RULE_ACTIVE: &str = r#"{"id":"r1","rule_text":"Bash(rm -rf ~/Library/Caches/:*)","summary":"s","kind":"path_prefix","scope":"repo","root":"/work/proj","created_at_ms":1760000000000,"created_from_request_id":"req-1","uses":2,"active":true}"#;
const GOLDEN_RULE_INACTIVE: &str = r#"{"id":"r1","rule_text":"Bash(rm -rf ~/Library/Caches/:*)","summary":"s","kind":"path_prefix","scope":"repo","root":"/work/proj","created_at_ms":1760000000000,"created_from_request_id":"req-1","uses":2,"active":false,"inactive_reason":"no_longer_offered"}"#;

#[test]
fn the_three_persisted_rule_verbs_have_these_exact_wire_forms() {
    golden_client(
        remove_rule_msg("r1", Some("ab12")),
        r#"{"type":"approval_remove_rule","rule_id":"r1","operator_nonce":"ab12"}"#,
    );
    golden_client(
        remove_rule_msg("r1", None),
        r#"{"type":"approval_remove_rule","rule_id":"r1"}"#,
    );
    golden_client(
        keep_rules_msg("abc123", Some("ab12")),
        r#"{"type":"approval_rules_keep","file_sha256":"abc123","operator_nonce":"ab12"}"#,
    );
    golden_client(
        keep_rules_msg("abc123", None),
        r#"{"type":"approval_rules_keep","file_sha256":"abc123"}"#,
    );
    golden_client(
        discard_rules_msg(Some("ab12")),
        r#"{"type":"approval_rules_discard","operator_nonce":"ab12"}"#,
    );
    golden_client(
        discard_rules_msg(None),
        r#"{"type":"approval_rules_discard"}"#,
    );
}

#[test]
fn an_allow_always_decision_has_this_exact_wire_form_with_its_scope() {
    golden_client(
        ClientMsg::ApprovalAnswer {
            request_id: "r1".into(),
            decision: ApprovalDecision {
                kind: DecisionKind::AllowAlways,
                note: None,
                answers: None,
                candidate_id: Some("c1".into()),
                rule_text: Some("Bash(ls /a/b)".into()),
                scope: Some(RuleScopeChoice::Repo),
            },
            window_id: "win-1".into(),
            operator_nonce: Some("ab12".into()),
        },
        r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"allow_always","candidate_id":"c1","rule_text":"Bash(ls /a/b)","scope":"repo"},"window_id":"win-1","operator_nonce":"ab12"}"#,
    );
    let all_repos = serde_json::to_string(&RuleScopeChoice::AllRepos).unwrap();
    assert_eq!(all_repos, r#""all_repos""#);
    // Every other decision still leaves `scope` off the wire.
    assert!(!serde_json::to_string(&allow_once())
        .unwrap()
        .contains("scope"));
}

#[test]
fn approval_rules_has_this_exact_wire_form() {
    golden_server(
        ServerMsg::ApprovalRules {
            rules: vec![],
            quarantined: None,
            path: "/h/.nostromo/approvals/rules.json".into(),
        },
        r#"{"type":"approval_rules","rules":[],"path":"/h/.nostromo/approvals/rules.json"}"#,
    );
    golden_server(
        ServerMsg::ApprovalRules {
            rules: vec![golden_rule(true), golden_rule(false)],
            quarantined: None,
            path: "/p/rules.json".into(),
        },
        &format!(
            r#"{{"type":"approval_rules","rules":[{GOLDEN_RULE_ACTIVE},{GOLDEN_RULE_INACTIVE}],"path":"/p/rules.json"}}"#
        ),
    );
    golden_server(
        ServerMsg::ApprovalRules {
            rules: vec![],
            quarantined: Some(RulesQuarantineWire {
                reason: "external_change".into(),
                file_sha256: "abc123".into(),
                rules_in_file: vec![golden_rule(false)],
            }),
            path: "/p/rules.json".into(),
        },
        &format!(
            r#"{{"type":"approval_rules","rules":[],"quarantined":{{"reason":"external_change","file_sha256":"abc123","rules_in_file":[{GOLDEN_RULE_INACTIVE}]}},"path":"/p/rules.json"}}"#
        ),
    );
    // An AllRepos rule has no `root` on the wire.
    let mut all = golden_rule(true);
    all.scope = RuleScopeChoice::AllRepos;
    all.root = None;
    let json = serde_json::to_value(&all).unwrap();
    assert_eq!(json["scope"], "all_repos");
    assert!(json.get("root").is_none());
}

#[test]
fn the_new_refusal_codes_and_their_reason_have_these_exact_wire_forms() {
    for (code, name) in [
        (AnswerRefusal::RuleRefused, "rule_refused"),
        (AnswerRefusal::RuleWriteFailed, "rule_write_failed"),
        (AnswerRefusal::RulesQuarantined, "rules_quarantined"),
        (AnswerRefusal::RuleLimit, "rule_limit"),
    ] {
        assert_eq!(code.as_str(), name, "the audit log's name");
        golden_server(
            ServerMsg::ApprovalAnswerRefused {
                request_id: "r1".into(),
                code,
                outcome: None,
                reason: None,
            },
            &format!(r#"{{"type":"approval_answer_refused","request_id":"r1","code":"{name}"}}"#),
        );
    }
    golden_server(
        ServerMsg::ApprovalAnswerRefused {
            request_id: "r1".into(),
            code: AnswerRefusal::RuleRefused,
            outcome: None,
            reason: Some("The guard blocks this command, so no rule can cover it.".into()),
        },
        r#"{"type":"approval_answer_refused","request_id":"r1","code":"rule_refused","reason":"The guard blocks this command, so no rule can cover it."}"#,
    );
    golden_server(
        ServerMsg::ApprovalAnswerRefused {
            request_id: "r1".into(),
            code: AnswerRefusal::AlreadyResolved,
            outcome: Some("allowed_once".into()),
            reason: None,
        },
        r#"{"type":"approval_answer_refused","request_id":"r1","code":"already_resolved","outcome":"allowed_once"}"#,
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Conversation history (session history 1): the operator gate and the welcome
// ═════════════════════════════════════════════════════════════════════════════

fn every_conversation_verb() -> Vec<ClientMsg> {
    vec![
        ClientMsg::ConversationHistoryGet {
            request_id: "r".into(),
        },
        ClientMsg::ConversationResume {
            request_id: "r".into(),
            id: "sid-conv".into(),
            new_tag: "cody-resumed".into(),
            place: Some("/elsewhere".into()),
            no_codebase_folder: Some("/space".into()),
            confirm_active_elsewhere: true,
            agent: Some("cody".into()),
        },
        ClientMsg::ConversationHistoryRename {
            request_id: "r".into(),
            id: "sid-conv".into(),
            title: Some("A new title".into()),
        },
        ClientMsg::ConversationResumeRelease {
            tag: "cody-resumed".into(),
        },
        ClientMsg::ConversationHistoryRemove {
            request_id: "r".into(),
            id: "sid-conv".into(),
        },
        ClientMsg::ConversationHistoryRestore {
            request_id: "r".into(),
            id: "sid-removed".into(),
        },
        ClientMsg::ConversationHistoryPurgeRemoved {
            request_id: "r".into(),
        },
        ClientMsg::ConversationHistorySettingsSet {
            request_id: "r".into(),
            first_prompts_enabled: Some(false),
            include_outside: Some(true),
        },
    ]
}

/// The four authored-PR hand-off verbs (Tell a focus, Start a session, Link).
fn every_authored_pr_verb() -> Vec<ClientMsg> {
    vec![
        ClientMsg::AuthoredPrPreviewRequest {
            request_id: "r".into(),
            repo: "o/r".into(),
            number: 1,
            target: nostromo::data::authored_prs::wire::PreviewTarget::Focus { tag: "x1".into() },
        },
        ClientMsg::AuthoredPrNotify {
            request_id: "r".into(),
            repo: "o/r".into(),
            number: 1,
            tag: "x1".into(),
            digest: "d".into(),
        },
        ClientMsg::AuthoredPrStartSession {
            request_id: "r".into(),
            repo: "o/r".into(),
            number: 1,
            folder: "/tmp".into(),
            agent: "claude".into(),
            digest: "d".into(),
        },
        ClientMsg::AuthoredPrLink {
            request_id: "r".into(),
            repo: "o/r".into(),
            number: 1,
            tag: Some("x1".into()),
        },
    ]
}

#[test]
fn every_authored_pr_hand_off_verb_from_a_local_process_that_is_not_the_app_is_refused_not_operator_app(
) {
    run(GUARDED, |rig| async move {
        let mut agent = rig.agent(vec![]).await;
        let verbs = every_authored_pr_verb();
        assert_eq!(verbs.len(), 4, "the fixture list names every hand-off verb");
        for verb in verbs {
            agent.send(&verb).await;
            let refused = agent
                .next("the not_operator_app refusal", |m| {
                    let result_err = |code: &str| code == "not_operator_app";
                    match m {
                        ServerMsg::AuthoredPrPreview { result, .. } => {
                            matches!(result, nostromo::data::authored_prs::wire::AuthoredPrResult::Err(e) if result_err(&e.code))
                        }
                        ServerMsg::AuthoredPrNotifyResult { result, .. } => {
                            matches!(result, nostromo::data::authored_prs::wire::AuthoredPrResult::Err(e) if result_err(&e.code))
                        }
                        ServerMsg::AuthoredPrStartSessionResult { result, .. } => {
                            matches!(result, nostromo::data::authored_prs::wire::AuthoredPrResult::Err(e) if result_err(&e.code))
                        }
                        ServerMsg::AuthoredPrLinkResult { result, .. } => {
                            matches!(result, nostromo::data::authored_prs::wire::AuthoredPrResult::Err(e) if result_err(&e.code))
                        }
                        _ => false,
                    }
                })
                .await;
            assert!(!matches!(refused, ServerMsg::Error { .. }), "{verb:?}");
        }
    });
}

/// Two conversations in the history: `sid-conv` (visible) and `sid-removed`
/// (soft-removed, waiting to be purged).
fn seed_conversations(rig: &Rig) -> nostromo::conversations::ConversationHistory {
    use nostromo::conversations::store::SpawnNote;
    let history = rig.session_mgr.lock().unwrap().conversations();
    let now = nostromo::conversations::now_ms();
    for (sid, tag) in [("sid-conv", "cody-orig"), ("sid-removed", "cody-gone")] {
        history.note_spawn(
            SpawnNote {
                tag,
                sid,
                agent: "cody",
                cwd: None,
                title: "A title",
                label: None,
                model: None,
                no_codebase: false,
            },
            now,
        );
        history.note_user_send(sid, "SEEDPROMPT hello", false, false, now);
        history.turn_completed(sid, true, false, now);
    }
    assert!(history.remove("sid-removed", now));
    history
}

fn is_conversation_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::ConversationHistory { .. }
            | ServerMsg::ConversationResumeResult { .. }
            | ServerMsg::ConversationHistoryChanged { .. }
            | ServerMsg::ConversationResumeFailed { .. }
    )
}

#[test]
fn the_welcome_advertises_conversation_history_v1_to_the_verified_app() {
    run(GUARDED, |rig| async move {
        let app = rig.app(true).await;
        assert!(
            app.features.iter().any(|f| f == "conversation_history_v1"),
            "{:?}",
            app.features
        );
    });
}

#[test]
fn every_conversation_verb_from_a_local_process_that_is_not_the_app_is_refused_and_changes_nothing()
{
    run(GUARDED, |rig| async move {
        let history = seed_conversations(&rig);
        let mut agent = rig.agent(vec![]).await;
        for verb in every_conversation_verb() {
            agent.send(&verb).await;
            let refused = agent
                .next("the refusal", |m| {
                    matches!(m, ServerMsg::Error { message } if message.contains("Nostromo app only"))
                })
                .await;
            assert!(matches!(refused, ServerMsg::Error { .. }), "{verb:?}");
        }
        settle().await;
        agent.sync().await;
        assert!(
            !agent.saw(is_conversation_frame),
            "a conversation frame reached a local process that is not the app"
        );
        // Nothing the verbs ask for happened.
        let kept = history.get("sid-conv").expect("not removed");
        assert!(kept.removed_at_ms.is_none(), "Remove ran");
        assert_eq!(kept.tag, "cody-orig", "Resume ran");
        assert!(history.first_prompts_enabled(), "Settings ran");
        let removed = history.get("sid-removed").expect("Purge ran");
        assert!(removed.removed_at_ms.is_some(), "Restore ran");
    });
}

/// A local process that is not the app cannot cancel a resume still inside its
/// reservation window; the app's own release still can.
#[test]
fn a_pending_conversation_resume_reservation_survives_a_release_from_a_local_process_that_is_not_the_app(
) {
    run(GUARDED, |rig| async move {
        let history = seed_conversations(&rig);
        let reply = rig
            .session_mgr
            .lock()
            .unwrap()
            .resume_conversation("sid-conv", "cody-resumed");
        assert!(
            matches!(reply, ServerMsg::ConversationResumeResult { ref tag, .. } if tag.as_deref() == Some("cody-resumed")),
            "{reply:?}"
        );
        let reserved = || history.pending_resume_for_tag("cody-resumed");
        assert_eq!(
            reserved(),
            Some(("sid-conv".to_string(), "cody-orig".to_string()))
        );

        let mut agent = rig.agent(vec![]).await;
        agent
            .send(&ClientMsg::ConversationResumeRelease {
                tag: "cody-resumed".into(),
            })
            .await;
        agent
            .next("the refusal", |m| {
                matches!(m, ServerMsg::Error { message } if message.contains("Nostromo app only"))
            })
            .await;
        settle().await;
        agent.sync().await;
        assert!(
            reserved().is_some(),
            "a release from a non-app process cancelled the reservation"
        );
        assert_eq!(history.get("sid-conv").unwrap().tag, "cody-resumed");

        // Control: the verified app's release gives the tag back.
        let mut app = rig.app(true).await;
        app.send(&ClientMsg::ConversationResumeRelease {
            tag: "cody-resumed".into(),
        })
        .await;
        for _ in 0..50 {
            if reserved().is_none() {
                break;
            }
            settle().await;
        }
        assert!(reserved().is_none(), "the app's release did not apply");
        assert_eq!(history.get("sid-conv").unwrap().tag, "cody-orig");
    });
}

#[test]
fn the_verified_app_is_answered_by_the_same_verbs_a_positive_control() {
    run(GUARDED, |rig| async move {
        seed_conversations(&rig);
        let mut app = rig.app(true).await;
        app.send(&ClientMsg::ConversationHistoryGet {
            request_id: "r1".into(),
        })
        .await;
        match app
            .next("the history", |m| {
                matches!(m, ServerMsg::ConversationHistory { .. })
            })
            .await
        {
            ServerMsg::ConversationHistory { entries, .. } => {
                assert_eq!(entries.len(), 1, "the removed entry is not listed");
                assert_eq!(entries[0].id, "sid-conv");
            }
            _ => unreachable!(),
        }
    });
}

#[test]
fn an_approval_pending_before_a_resume_can_never_be_answered_for_the_resumed_focus() {
    run(GUARDED, |mut rig| async move {
        let mut app = rig.app(true).await;
        let (old, wire) = rig.held(&mut app, "cody-1", "FIXTURE:simple_rm").await;
        app.wait_pending("cody-1", 1).await;
        // The conversation counts once a turn of it completed.
        let history = rig.session_mgr.lock().unwrap().conversations();
        history.turn_completed(&old.sid, true, false, nostromo::conversations::now_ms());
        assert!(history.get(&old.sid).unwrap().has_turn);

        // Resume it as a new focus (the old focus was removed; its child is stopped).
        let reply = rig
            .session_mgr
            .lock()
            .unwrap()
            .resume_conversation(&old.sid, "cody-2");
        assert!(
            matches!(reply, ServerMsg::ConversationResumeResult { ref tag, .. } if tag.as_deref() == Some("cody-2")),
            "{reply:?}"
        );
        let resumed = rig.spawn("cody-2");

        // The request from before is gone; an answer is refused and reaches no process.
        app.allow(&wire.request_id, "win-late").await;
        let (id, _code, _outcome) = app.next_refused().await;
        assert_eq!(id, wire.request_id);
        settle().await;
        old.assert_never_allowed();
        resumed.assert_no_control_responses();
        assert!(rig.broker.snapshot().is_empty());
    });
}
