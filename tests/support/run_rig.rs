//! A real daemon front end for the Run Command tests (`#[path]` include, like
//! the other `tests/support` files).
//!
//! `Daemon` binds what `nostromd` binds around a `TerminalManager` that has a
//! real audit file, a pane registry with some focuses in it, and a run manager
//! with short limits and a fake login shell (`configure_runs_for_test`). Who a
//! Unix connection "is" is decided by the fake peer verifier, scripted in
//! connect order. `Client` is one connection that keeps every frame it reads,
//! both decoded and as the raw JSON text.
//!
//! Every process, socket, audit file and working directory lives in a temp dir.
//! The process environment is set once, before anything starts: every variable
//! a terminal scrubs is put there so that a leak would show, and `HOME` points
//! into a scratch dir (nothing reads the real `~/.nostromo`).

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::peer_verify::testing::{app_info, script_info, FakePeerVerifier};
use nostromo::ipc::peer_verify::{PeerInfo, PeerVerifier};
use nostromo::ipc::protocol::{
    ClientMsg, RunGesture, RunOutcome, RunOutputWire, ServerMsg, Topic, PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::SessionManager;
use nostromo::terminal::audit::AuditLog;
use nostromo::terminal::run::RunLimits;
use nostromo::terminal::store::TerminalStore;
use nostromo::terminal::{TerminalConfig, TerminalManager};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;

pub const WAIT: Duration = Duration::from_secs(20);
pub const TAG: &str = "run-it";
pub const OTHER_TAG: &str = "run-it-other";
/// The capability that makes an operator connection a run viewer.
pub const RUN_UI: &str = "run_command_ui";

/// Variables a run must NOT inherit (the terminals' own scrub list).
pub const LEAKY_VARS: &[&str] = &[
    "NOSTROMO_PTY_ID",
    "NOSTROMO_VIEW_ID",
    "NOSTROMO_FOCUS_TAG",
    "NOSTROMO_SESSION_ID",
    "NOSTROMO_MCP_SOCKET",
    "NOSTROMO_PTY",
    "NOSTROMO_GUARD_BIN",
    "NOSTROMO_APPROVALS_DIR",
    "CLAUDECODE",
];

/// Once per test process, before any daemon or shell starts.
pub fn isolate_process_env() -> PathBuf {
    static ONCE: Once = Once::new();
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.call_once(|| {
        let scratch = std::env::temp_dir().join(format!("run-it-home-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("scratch home");
        let scratch = std::fs::canonicalize(scratch).expect("canonical scratch home");
        for var in LEAKY_VARS {
            std::env::set_var(var, format!("leaked-{var}"));
        }
        std::env::set_var("NOSTROMO_APPROVALS_DIR", scratch.join("approvals"));
        std::env::set_var("NOSTROMO_MCP_SOCKET", scratch.join("mcp.sock"));
        std::env::set_var("NOSTROMO_GUARD_BIN", scratch.join("no-such-guard"));
        std::env::set_var("HOME", &scratch);
        HOME.set(scratch).ok();
    });
    HOME.get().expect("set above").clone()
}

// ── small utilities ──────────────────────────────────────────────────────────

pub fn find_sub(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

pub fn contains(hay: &str, needle: &str) -> bool {
    find_sub(hay.as_bytes(), needle.as_bytes())
}

pub async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Is `pid` a live process (a zombie is dead)?
pub fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let after_name = stat.rsplit(')').next().unwrap_or("");
            !matches!(
                after_name.trim_start().chars().next(),
                Some('Z') | Some('X')
            )
        }
        // SAFETY: signal 0 only probes.
        Err(_) => unsafe { libc::kill(pid, 0) == 0 },
    }
}

pub fn pid_from(path: &Path) -> Option<i32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Every parsable line of every audit file in the directory (rotated too).
pub fn read_audit(path: &Path) -> Vec<Value> {
    audit_text(path)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The whole audit directory as text.
pub fn audit_text(path: &Path) -> String {
    let dir = path.parent().expect("audit dir");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    files
        .iter()
        .map(|f| std::fs::read_to_string(f).unwrap_or_default())
        .collect()
}

pub fn quick_limits() -> RunLimits {
    RunLimits {
        timeout: Duration::from_secs(120),
        stop_grace: Duration::from_millis(300),
        flush_every: Duration::from_millis(20),
        shutdown_grace: Duration::from_millis(300),
        ..RunLimits::default()
    }
}

/// A fake login shell: it insists on `-l -c <script>`, counts the invocation,
/// sets a variable a login profile would set, and runs the script with
/// `/bin/sh`.
pub fn write_fake_shell(dir: &Path) -> (PathBuf, PathBuf) {
    let invocations = dir.join("invocations");
    let shell = dir.join("login-shell");
    std::fs::write(
        &shell,
        format!(
            "#!/bin/sh\n\
             if [ \"$#\" -ne 3 ] || [ \"$1\" != \"-l\" ] || [ \"$2\" != \"-c\" ]; then\n\
             echo \"FAKE-SHELL-BAD-ARGV: $*\"\n\
             exit 97\n\
             fi\n\
             echo run >> '{}'\n\
             PROFVAR=fromprofile\n\
             export PROFVAR\n\
             exec /bin/sh -c \"$3\"\n",
            invocations.display()
        ),
    )
    .expect("write the fake shell");
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    (shell, invocations)
}

pub fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .count()
}

// ── the wire client ──────────────────────────────────────────────────────────

/// What a `run_command_finished` frame said.
#[derive(Debug, Clone)]
pub struct Fin {
    pub outcome: RunOutcome,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub output: RunOutputWire,
}

pub fn fin_of(m: &ServerMsg, id: &str) -> Option<Fin> {
    match m {
        ServerMsg::RunCommandFinished {
            run_id,
            outcome,
            exit_code,
            duration_ms,
            output,
        } if run_id == id => Some(Fin {
            outcome: *outcome,
            exit_code: *exit_code,
            duration_ms: *duration_ms,
            output: output.clone(),
        }),
        _ => None,
    }
}

pub fn is_run_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::RunCommandStarted { .. }
            | ServerMsg::RunCommandOutput { .. }
            | ServerMsg::RunCommandFinished { .. }
            | ServerMsg::RunCommandRefused { .. }
            | ServerMsg::RunCommandSnapshotBegin { .. }
            | ServerMsg::RunCommandSnapshotRun { .. }
            | ServerMsg::RunCommandSnapshotEnd { .. }
            | ServerMsg::RunCommandRunError { .. }
    )
}

pub fn msg_type(m: &ServerMsg) -> String {
    serde_json::to_value(m)
        .ok()
        .and_then(|v| v["type"].as_str().map(str::to_string))
        .unwrap_or_else(|| "?".into())
}

/// One connection. A background task reads frames so a timed-out wait never
/// cancels a half-read frame.
pub struct Client<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> {
    writer: tokio::io::WriteHalf<S>,
    rx: mpsc::UnboundedReceiver<Result<(ServerMsg, String), String>>,
    reader: tokio::task::JoinHandle<()>,
    /// Every frame read, in order.
    pub log: Vec<ServerMsg>,
    /// The same frames as the JSON text the daemon sent.
    pub raw: Vec<String>,
    pub nonce: Option<String>,
    pub features: Vec<String>,
    pub closed: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Drop for Client<S> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Client<S> {
    pub fn new(stream: S) -> Self {
        let (mut read_half, writer) = tokio::io::split(stream);
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            loop {
                let Ok(bytes) = read_frame(&mut read_half).await else {
                    break;
                };
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let parsed = serde_json::from_slice::<ServerMsg>(&bytes)
                    .map(|m| (m, text.clone()))
                    .map_err(|e| format!("{e}: {}", &text[..text.len().min(300)]));
                if tx.send(parsed).is_err() {
                    break;
                }
            }
        });
        Self {
            writer,
            rx,
            reader,
            log: Vec::new(),
            raw: Vec::new(),
            nonce: None,
            features: Vec::new(),
            closed: false,
        }
    }

    /// Hello (with `claim` as `client_kind`) -> Welcome -> Subscribe -> synced.
    pub async fn handshake(
        stream: S,
        claim: Option<&str>,
        topics: Vec<Topic>,
        caps: &[&str],
    ) -> Self {
        let mut c = Self::new(stream);
        c.send(&ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "run-command-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: claim.map(str::to_string),
            client_build: None,
            role: None,
        })
        .await;
        let (_, welcome) = c
            .wait_since(0, "a Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await;
        if let ServerMsg::Welcome {
            operator_nonce,
            features,
            ..
        } = welcome
        {
            c.nonce = operator_nonce;
            c.features = features;
        }
        c.subscribe(topics, caps).await;
        c
    }

    /// A (re)subscribe declaring `caps`, echoing the Welcome's nonce, synced.
    pub async fn subscribe(&mut self, topics: Vec<Topic>, caps: &[&str]) {
        let nonce = self.nonce.clone();
        self.send(&ClientMsg::Subscribe {
            topics,
            renders_decisions: false,
            renders_approvals: false,
            capabilities: caps.iter().map(|s| s.to_string()).collect(),
            operator_nonce: nonce,
            resume: Default::default(),
            seq_epoch: None,
        })
        .await;
        self.sync().await;
    }

    pub async fn send(&mut self, msg: &ClientMsg) {
        write_frame(&mut self.writer, &serde_json::to_vec(msg).unwrap())
            .await
            .expect("write frame");
    }

    fn ingest(&mut self, msg: ServerMsg, raw: String) {
        self.log.push(msg);
        self.raw.push(raw);
    }

    /// Read one frame within `within`; false on timeout or a closed connection.
    pub async fn pump(&mut self, within: Duration) -> bool {
        match tokio::time::timeout(within, self.rx.recv()).await {
            Ok(Some(Ok((msg, raw)))) => {
                self.ingest(msg, raw);
                true
            }
            Ok(Some(Err(e))) => panic!("undecodable server frame: {e}"),
            Ok(None) => {
                self.closed = true;
                false
            }
            Err(_) => false,
        }
    }

    pub fn mark(&self) -> usize {
        self.log.len()
    }

    pub fn summary(&self) -> String {
        self.log.iter().map(msg_type).collect::<Vec<_>>().join(", ")
    }

    /// The first frame at or after log index `from` that `pred` accepts,
    /// waiting for it if it has not arrived.
    pub async fn wait_since(
        &mut self,
        from: usize,
        what: &str,
        pred: impl Fn(&ServerMsg) -> bool,
    ) -> (usize, ServerMsg) {
        self.wait_since_for(from, what, WAIT, pred).await
    }

    pub async fn wait_since_for(
        &mut self,
        from: usize,
        what: &str,
        timeout: Duration,
        pred: impl Fn(&ServerMsg) -> bool,
    ) -> (usize, ServerMsg) {
        let deadline = Instant::now() + timeout;
        let mut i = from;
        loop {
            while i < self.log.len() {
                if pred(&self.log[i]) {
                    return (i, self.log[i].clone());
                }
                i += 1;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.pump(left).await {
                panic!(
                    "timed out waiting for {what} (connection closed: {}); frames seen: [{}]",
                    self.closed,
                    self.summary()
                );
            }
        }
    }

    /// Ping and read to the Pong. The daemon answers it only after earlier
    /// targeted frames of this connection were written.
    pub async fn sync(&mut self) {
        let from = self.mark();
        self.send(&ClientMsg::Ping).await;
        self.wait_since(from, "a Pong", |m| matches!(m, ServerMsg::Pong))
            .await;
    }

    /// Keep reading for `d` (collecting frames).
    pub async fn settle(&mut self, d: Duration) {
        let end = Instant::now() + d;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            if !self.pump(left).await && self.closed {
                return;
            }
        }
    }

    pub async fn settle_ms(&mut self, ms: u64) {
        self.settle(Duration::from_millis(ms)).await;
    }

    // ── the run verbs ────────────────────────────────────────────────────────

    /// Send `run_command_start`; returns its `client_request_id`.
    pub async fn start(&mut self, tag: &str, script: &str, cwd: Option<&Path>) -> String {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        let request_id = format!(
            "req-{}",
            N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        self.send(&ClientMsg::RunCommandStart {
            client_request_id: request_id.clone(),
            tag: tag.into(),
            script: script.into(),
            cwd: cwd.map(|p| p.display().to_string()),
            gesture: RunGesture::Modal,
            source: Default::default(),
        })
        .await;
        request_id
    }

    /// The `run_id` of the `run_command_started` answering `request_id`.
    pub async fn started(&mut self, request_id: &str) -> String {
        let (_, m) = self
            .wait_since(0, "run_command_started", |m| {
                matches!(m, ServerMsg::RunCommandStarted { client_request_id: Some(id), .. } if id == request_id)
            })
            .await;
        match m {
            ServerMsg::RunCommandStarted { run_id, .. } => run_id,
            _ => unreachable!(),
        }
    }

    /// `(code, detail)` of the `run_command_refused` answering `request_id`.
    pub async fn refusal(&mut self, request_id: &str) -> (String, String) {
        let (_, m) = self
            .wait_since(0, "run_command_refused", |m| {
                matches!(m, ServerMsg::RunCommandRefused { client_request_id, .. } if client_request_id == request_id)
            })
            .await;
        match m {
            ServerMsg::RunCommandRefused { code, detail, .. } => (code, detail),
            _ => unreachable!(),
        }
    }

    pub async fn finished(&mut self, run_id: &str) -> Fin {
        let (_, m) = self
            .wait_since(0, "run_command_finished", |m| fin_of(m, run_id).is_some())
            .await;
        fin_of(&m, run_id).unwrap()
    }

    /// Start `script` in `TAG` (in `cwd`) and wait for it to finish.
    pub async fn run(&mut self, script: &str, cwd: Option<&Path>) -> (String, Fin) {
        let req = self.start(TAG, script, cwd).await;
        let id = self.started(&req).await;
        let fin = self.finished(&id).await;
        (id, fin)
    }

    pub async fn stop(&mut self, run_id: &str) {
        self.send(&ClientMsg::RunCommandStop {
            run_id: run_id.into(),
        })
        .await;
    }

    /// The live text of `run_id` received so far.
    pub fn live_text(&self, run_id: &str) -> String {
        self.log
            .iter()
            .filter_map(|m| match m {
                ServerMsg::RunCommandOutput {
                    run_id: id, text, ..
                } if id == run_id => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub fn run_frames(&self) -> Vec<&ServerMsg> {
        self.log.iter().filter(|m| is_run_frame(m)).collect()
    }

    /// The first whole snapshot (`Begin` .. `End`) at or after log index
    /// `from`, waiting for it. Checks the count contract: exactly `Begin.runs`
    /// run-or-error frames between the two, no other run frame among them, and
    /// `End` adding up (`delivered + failed == runs`, both true).
    pub async fn snapshot_whole_since(&mut self, from: usize) -> WholeSnapshot {
        let (begin_at, begin) = self
            .wait_since(from, "run_command_snapshot_begin", |m| {
                matches!(m, ServerMsg::RunCommandSnapshotBegin { .. })
            })
            .await;
        let ServerMsg::RunCommandSnapshotBegin { runs: promised } = begin else {
            unreachable!()
        };
        let (end_at, end) = self
            .wait_since(begin_at + 1, "run_command_snapshot_end", |m| {
                matches!(m, ServerMsg::RunCommandSnapshotEnd { .. })
            })
            .await;
        let ServerMsg::RunCommandSnapshotEnd { delivered, failed } = end else {
            unreachable!()
        };
        let mut snap = WholeSnapshot {
            promised,
            begin_at,
            end_at,
            runs: Vec::new(),
            failed: Vec::new(),
        };
        for m in &self.log[begin_at + 1..end_at] {
            match m {
                ServerMsg::RunCommandSnapshotRun { run } => snap.runs.push(run.clone()),
                ServerMsg::RunCommandRunError { run_id, code } => {
                    assert_eq!(code, "frame_too_large", "the only reason a run is missing");
                    snap.failed.push(run_id.clone());
                }
                other => assert!(
                    !is_run_frame(other),
                    "a run frame was interleaved in the snapshot: {}",
                    msg_type(other)
                ),
            }
        }
        assert_eq!(
            snap.runs.len() + snap.failed.len(),
            promised as usize,
            "Begin promised {promised} frames; frames: [{}]",
            self.summary()
        );
        assert_eq!(delivered, snap.runs.len() as u64, "End.delivered is true");
        assert_eq!(failed, snap.failed.len() as u64, "End.failed is true");
        assert_eq!(delivered + failed, promised, "End adds up to Begin");
        snap
    }

    /// The runs of the first whole snapshot at or after `from` (the contract
    /// of [`Self::snapshot_whole_since`] is checked on the way).
    pub async fn snapshot_since(
        &mut self,
        from: usize,
    ) -> Vec<nostromo::ipc::protocol::RunInfoWire> {
        self.snapshot_whole_since(from).await.runs
    }
}

/// A snapshot as one connection received it, `Begin` to `End`.
#[derive(Debug, Clone)]
pub struct WholeSnapshot {
    /// What `Begin` said.
    pub promised: u64,
    pub begin_at: usize,
    pub end_at: usize,
    /// The runs delivered whole, in the order sent.
    pub runs: Vec<nostromo::ipc::protocol::RunInfoWire>,
    /// The ids a `RunCommandRunError` named instead.
    pub failed: Vec<String>,
}

pub type Unix = Client<UnixStream>;
pub type Tcp = Client<TcpStream>;

// ── the daemon under test ────────────────────────────────────────────────────

/// Who the fake verifier says the n-th Unix connection is, in connect order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Peer {
    /// The genuine, pinned Mac app (still needs the `mac_app` claim).
    App,
    /// The genuine app, but a process with this pid: the verifier's
    /// answer-time re-inspection can then be switched for this connection
    /// alone (see [`SwitchVerifier`]).
    AppPid(i32),
    /// An ordinary local process (an agent's script).
    Script,
}

pub fn peer_verifier(peers: &[Peer]) -> FakePeerVerifier {
    let script: Vec<Option<PeerInfo>> = peers
        .iter()
        .map(|p| {
            Some(match p {
                Peer::App => app_info(),
                Peer::AppPid(pid) => PeerInfo {
                    pid: *pid,
                    ..app_info()
                },
                Peer::Script => script_info(),
            })
        })
        .collect();
    FakePeerVerifier::scripted(script, Some(script_info()))
}

/// The scripted verifier, plus control over the answer-time re-inspection of
/// an operator connection (`PeerOrigin::still_the_operator`, which the daemon
/// runs before it acts on a start or a stop): it passes unless the test says
/// otherwise, per connection (by the pid it was accepted with), and it can be
/// made to wait until the test lets it answer.
pub struct SwitchVerifier {
    inner: FakePeerVerifier,
    failing: Mutex<HashSet<i32>>,
    holding: Mutex<HashSet<i32>>,
    released: Condvar,
    blocked: AtomicUsize,
}

impl SwitchVerifier {
    pub fn new(peers: &[Peer]) -> Self {
        Self {
            inner: peer_verifier(peers),
            failing: Mutex::new(HashSet::new()),
            holding: Mutex::new(HashSet::new()),
            released: Condvar::new(),
            blocked: AtomicUsize::new(0),
        }
    }

    /// From now on the connection accepted with `pid` fails its re-inspection:
    /// it is no longer the process that was verified.
    pub fn fail(&self, pid: i32) {
        self.failing.lock().unwrap().insert(pid);
    }

    /// The connection accepted with `pid` passes its re-inspection again.
    pub fn pass(&self, pid: i32) {
        self.failing.lock().unwrap().remove(&pid);
    }

    /// Re-inspections of `pid` wait until [`Self::release`].
    pub fn hold(&self, pid: i32) {
        self.holding.lock().unwrap().insert(pid);
    }

    /// Let held re-inspections of `pid` answer (pass, or fail if [`Self::fail`]
    /// was called for it).
    pub fn release(&self, pid: i32) {
        self.holding.lock().unwrap().remove(&pid);
        self.released.notify_all();
    }

    /// How many re-inspections are waiting to be released.
    pub fn blocked(&self) -> usize {
        self.blocked.load(Ordering::SeqCst)
    }
}

impl PeerVerifier for SwitchVerifier {
    fn inspect(&self, fd: BorrowedFd<'_>, verify_code: bool) -> Option<PeerInfo> {
        self.inner.inspect(fd, verify_code)
    }

    fn reinspect(&self, _fd: BorrowedFd<'_>, accepted: &PeerInfo) -> Option<PeerInfo> {
        let mut held = self.holding.lock().unwrap();
        if held.contains(&accepted.pid) {
            self.blocked.fetch_add(1, Ordering::SeqCst);
            while held.contains(&accepted.pid) {
                held = self.released.wait(held).unwrap();
            }
            self.blocked.fetch_sub(1, Ordering::SeqCst);
        }
        drop(held);
        if self.failing.lock().unwrap().contains(&accepted.pid) {
            None
        } else {
            Some(accepted.clone())
        }
    }
}

pub struct Opts {
    pub limits: RunLimits,
    pub audit_unavailable: bool,
    /// Also bind a WebSocket listener with a device registry (paired phones).
    pub ws: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            limits: quick_limits(),
            audit_unavailable: false,
            ws: false,
        }
    }
}

pub struct Daemon {
    pub server: Server,
    pub socket_path: PathBuf,
    pub tcp_port: u16,
    pub ws_port: Option<u16>,
    pub registry: Option<Arc<nostromo::ipc::devices::DeviceRegistry>>,
    pub terminals: Arc<Mutex<TerminalManager>>,
    pub panes: Arc<Mutex<PaneRegistry>>,
    pub session_mgr: Arc<Mutex<SessionManager>>,
    /// Who each Unix connection is, and whether it still passes the daemon's
    /// answer-time re-inspection.
    pub verifier: Arc<SwitchVerifier>,
    pub audit_path: PathBuf,
    pub invocations: PathBuf,
    /// Canonical path of the directory scripts run in.
    pub work: PathBuf,
    pub home: PathBuf,
    pub tmp: TempDir,
}

impl Drop for Daemon {
    /// No test may leave a process behind.
    fn drop(&mut self) {
        self.terminals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shutdown();
        self.session_mgr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown();
    }
}

impl Daemon {
    pub async fn start(peers: &[Peer]) -> Daemon {
        Self::start_with(peers, Opts::default()).await
    }

    pub async fn start_with(peers: &[Peer], opts: Opts) -> Daemon {
        let home = isolate_process_env();
        let tmp = TempDir::new().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonicalize");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let panes = Arc::new(Mutex::new(PaneRegistry::in_memory()));
        {
            let mut p = panes.lock().unwrap();
            p.get_or_init(TAG);
            p.get_or_init(OTHER_TAG);
        }
        let audit_path = root.join("audit").join("terminal.jsonl");
        let audit = if opts.audit_unavailable {
            AuditLog::unavailable()
        } else {
            AuditLog::open(&audit_path).expect("open the audit log")
        };
        let terminals = TerminalManager::new(TerminalConfig {
            audit,
            store: TerminalStore::at(root.join("daemon-terminals.json")),
            pane_registry: Some(Arc::clone(&panes)),
        });
        let (shell, invocations) = write_fake_shell(&root);
        terminals
            .lock()
            .unwrap()
            .configure_runs_for_test(opts.limits, shell);

        let socket_path = root.join("test.sock");
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            root.join("sessions.json"),
        )));
        let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
        let verifier = Arc::new(SwitchVerifier::new(peers));
        let server = Server::bind(
            &socket_path,
            Arc::clone(&session_mgr),
            root.join("perri-state"),
            Arc::clone(&decisions),
            Arc::clone(&verifier) as Arc<dyn PeerVerifier>,
            false,
            Arc::clone(&terminals),
        )
        .expect("bind unix socket");
        let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tcp listener");
        let tcp_port = tcp_listener.local_addr().expect("local addr").port();
        server.bind_tcp(
            tcp_listener,
            Arc::clone(&session_mgr),
            root.join("perri-state"),
            Arc::clone(&decisions),
        );
        let (mut ws_port, mut registry) = (None, None);
        if opts.ws {
            let ws = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind ws");
            let port = ws.local_addr().unwrap().port();
            let reg = Arc::new(
                nostromo::ipc::devices::DeviceRegistry::load(root.join("devices.json"))
                    .expect("a new registry"),
            );
            let hub = nostromo::ipc::device_hub::DeviceHub::new(
                Arc::clone(&reg),
                Duration::from_secs(300),
                "127.0.0.1".into(),
                port,
            );
            server.bind_ws_with_limits(
                ws,
                hub,
                Arc::clone(&session_mgr),
                root.join("perri-state"),
                decisions,
                nostromo::ipc::ws::WsLimits::default(),
            );
            ws_port = Some(port);
            registry = Some(reg);
        }

        Daemon {
            server,
            socket_path,
            tcp_port,
            ws_port,
            registry,
            terminals,
            panes,
            session_mgr,
            verifier,
            audit_path,
            invocations,
            work,
            home,
            tmp,
        }
    }

    /// A Unix connection claiming `claim`, subscribed to `topics` (empty:
    /// everything) and declaring `caps`.
    pub async fn unix(&self, topics: Vec<Topic>, claim: Option<&str>, caps: &[&str]) -> Unix {
        let stream = UnixStream::connect(&self.socket_path)
            .await
            .expect("unix connect");
        Client::handshake(stream, claim, topics, caps).await
    }

    /// The operator app declaring `run_command_ui`: the verifier must have
    /// said "app" for this connection.
    pub async fn app(&self) -> Unix {
        let c = self.unix(vec![], Some("mac_app"), &[RUN_UI]).await;
        assert!(
            c.nonce.is_some(),
            "the verified app's Welcome must carry an operator_nonce (is the Peer list right?)"
        );
        c
    }

    /// The operator app that declares other capabilities but not `run_command_ui`.
    pub async fn app_without_run_ui(&self) -> Unix {
        let c = self.unix(vec![], Some("mac_app"), &["terminal_ui"]).await;
        assert!(c.nonce.is_some(), "expected a verified operator app");
        c
    }

    /// A local process that does not claim to be the app.
    pub async fn script(&self) -> Unix {
        let c = self.unix(vec![], None, &[]).await;
        assert!(c.nonce.is_none(), "a non-operator gets no operator_nonce");
        c
    }

    /// A local process that claims to be the app and also claims `run_command_ui`
    /// (the verifier says it is not).
    pub async fn script_claiming_app_and_run_ui(&self) -> Unix {
        let c = self.unix(vec![], Some("mac_app"), &[RUN_UI]).await;
        assert!(
            c.nonce.is_none(),
            "a claim without a verified bundle is no operator"
        );
        c
    }

    /// A TCP connection (it claims `mac_app` and `run_command_ui`; neither
    /// lifts a network peer).
    pub async fn tcp(&self) -> Tcp {
        let stream = TcpStream::connect(("127.0.0.1", self.tcp_port))
            .await
            .expect("tcp connect");
        Client::handshake(stream, Some("mac_app"), vec![], &[RUN_UI]).await
    }

    pub fn audit(&self) -> Vec<Value> {
        read_audit(&self.audit_path)
    }

    pub fn audit_text(&self) -> String {
        audit_text(&self.audit_path)
    }

    /// The audit lines `pred` accepts, waiting until there are `n`.
    pub async fn wait_audit(
        &self,
        what: &str,
        n: usize,
        pred: impl Fn(&Value) -> bool,
    ) -> Vec<Value> {
        let deadline = Instant::now() + WAIT;
        loop {
            let hits: Vec<Value> = self.audit().into_iter().filter(|l| pred(l)).collect();
            if hits.len() >= n {
                return hits;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {n} audit line(s): {what}; audit so far: {:#?}",
                self.audit()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn invocation_count(&self) -> usize {
        count_lines(&self.invocations)
    }

    pub fn terminal_count(&self) -> usize {
        self.terminals.lock().unwrap().list().len()
    }

    pub fn pane_ids(&self, tag: &str) -> Vec<String> {
        self.panes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pane_ids(tag)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }
}

/// A map of `type` -> count over a frame list (for assertions on what arrived).
pub fn type_counts(frames: &[ServerMsg]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for m in frames {
        *counts.entry(msg_type(m)).or_insert(0) += 1;
    }
    counts
}
