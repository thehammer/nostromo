//! Run one command with no terminal, for the operator's own app.
//!
//! [`RunManager`] (owned by `TerminalManager`) starts `<shell> -l -c <script>`
//! in a focus's working directory, streams its output to the operator-app
//! connections that declared `run_command_ui`, and keeps a bounded, memory-only
//! record of each run. The session in the focus never learns of it.
//!
//! **Who may start one.** Only the verified Mac app: every method that starts
//! or stops a run takes an [`OperatorCap`]. Run frames are written only to the
//! targeted channels of `run_command_ui` operator connections registered here;
//! never to `broadcast_tx`, a session, the activity feed, a log or the audit
//! trail (which gets counts and a SHA-256 of the command).
//!
//! Threads per run: a **reader** (pipe to the output buffer), a **waiter**
//! (waits for the shell without reaping it, reaps under the signal lock, then
//! finishes the record) and a **ticker** (live flushes, stop and timeout).

mod output;
mod process;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;
use uuid::Uuid;

use super::access::OperatorCap;
use super::audit::{AuditEvent, AuditLog};
use super::session::SignalOps;
use crate::ipc::protocol::{
    RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg,
};
use output::{decodable_prefix, OutputBuffer};
use process::Proc;

/// How long the waiter lets the reader drain once the shell has exited.
const DRAIN_WAIT: Duration = Duration::from_secs(1);
/// Bytes per blocking read of the output pipe.
const READ_CHUNK: usize = 8 * 1024;

/// Every limit of a run. Tests build one with short values; the daemon uses
/// [`RunLimits::default`].
#[derive(Debug, Clone)]
pub struct RunLimits {
    /// A run still going after this is stopped (`timed_out`).
    pub timeout: Duration,
    /// How long after SIGINT before SIGKILL.
    pub stop_grace: Duration,
    /// Lines of output kept (head and tail together).
    pub max_lines: usize,
    /// Bytes of output kept (head and tail together).
    pub max_bytes: usize,
    /// Runs in progress at once, in one focus.
    pub per_focus: usize,
    /// The largest script.
    pub max_script_bytes: usize,
    /// Finished runs kept, per focus.
    pub kept_per_focus: usize,
    /// How often live output is sent while it flows.
    pub flush_every: Duration,
    /// The most bytes of text in one `run_command_output` frame.
    pub max_frame_bytes: usize,
    /// At daemon shutdown: how long after SIGHUP before SIGKILL.
    pub shutdown_grace: Duration,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30 * 60),
            stop_grace: Duration::from_secs(5),
            max_lines: 2_000,
            max_bytes: 256 * 1024,
            per_focus: 3,
            max_script_bytes: 64 * 1024,
            kept_per_focus: 20,
            flush_every: Duration::from_millis(250),
            max_frame_bytes: 64 * 1024,
            shutdown_grace: Duration::from_secs(2),
        }
    }
}

/// What to run, and for whom.
#[derive(Debug, Clone)]
pub struct RunStart {
    pub client_request_id: Option<String>,
    pub tag: String,
    pub script: String,
    pub cwd: Option<String>,
    pub gesture: RunGesture,
    pub source: RunSource,
    /// `tag` as the audit trail names it (the opaque stand-in for a sensitive
    /// focus).
    pub audit_tag: String,
}

/// Why a start was refused. Nothing started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunRefusal {
    /// The connection did not declare `run_command_ui`.
    Forbidden,
    UnknownFocus,
    InvalidWorkingDirectory,
    EmptyCommand,
    CommandTooLong,
    RemoteShellCommand,
    LimitReached {
        per_focus: usize,
    },
    AuditUnavailable,
    ShuttingDown,
}

impl RunRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::Forbidden => "run_command_forbidden",
            Self::UnknownFocus => "unknown_focus",
            Self::InvalidWorkingDirectory => "invalid_working_directory",
            Self::EmptyCommand => "empty_command",
            Self::CommandTooLong => "command_too_long",
            Self::RemoteShellCommand => "remote_shell_command",
            Self::LimitReached { .. } => "run_limit_reached",
            Self::AuditUnavailable => "run_audit_unavailable",
            Self::ShuttingDown => "shutting_down",
        }
    }

    pub fn detail(self) -> String {
        match self {
            Self::Forbidden => "Only the Nostromo app can run a command.".into(),
            Self::UnknownFocus => "That focus does not exist on this Mac.".into(),
            Self::InvalidWorkingDirectory => {
                "The working directory must be an existing absolute path.".into()
            }
            Self::EmptyCommand => "There is no command to run.".into(),
            Self::CommandTooLong => "The command is longer than 64 KiB.".into(),
            Self::RemoteShellCommand => {
                "A command that opens a remote or production shell cannot be run here.".into()
            }
            Self::LimitReached { per_focus } => {
                format!("{per_focus} commands are already running in this focus")
            }
            Self::AuditUnavailable => "The audit log is unavailable, so nothing was run.".into(),
            Self::ShuttingDown => "The daemon is stopping.".into(),
        }
    }
}

/// Which shell runs the script.
#[derive(Debug, Clone)]
pub enum Shell {
    /// The user's login shell, resolved as ⌘T resolves it.
    Login,
    /// A fixed program (tests).
    Fixed(PathBuf),
}

impl Shell {
    fn path(&self) -> PathBuf {
        match self {
            Self::Login => {
                PathBuf::from(portable_pty::CommandBuilder::new_default_prog().get_shell())
            }
            Self::Fixed(p) => p.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopKind {
    User,
    TimedOut,
    Shutdown,
}

struct Active {
    proc: Arc<Proc>,
    buffer: OutputBuffer,
    live: Live,
    stop: Option<StopKind>,
    interrupted_at: Option<Instant>,
    killed: bool,
    started: Instant,
}

/// What of the output the live view still shows.
struct Live {
    /// Raw bytes not yet sent.
    pending: Vec<u8>,
    sent: usize,
    budget: usize,
    /// The view is full: only a count of omitted lines goes on.
    closed: bool,
    last_flush: Instant,
    last_omitted: u64,
}

struct Done {
    outcome: RunOutcome,
    exit_code: Option<i32>,
    duration_ms: u64,
    output: RunOutputWire,
}

enum State {
    Running(Box<Active>),
    Finished(Done),
}

struct Run {
    id: String,
    tag: String,
    audit_tag: String,
    script: String,
    cwd: String,
    started_at: DateTime<Utc>,
    source: RunSource,
    gesture: RunGesture,
    state: State,
}

impl Run {
    fn info(&self) -> RunInfoWire {
        let (outcome, exit_code, duration_ms, output) = match &self.state {
            State::Running(a) => (None, None, None, a.buffer.wire()),
            State::Finished(d) => (
                Some(d.outcome),
                d.exit_code,
                Some(d.duration_ms),
                d.output.clone(),
            ),
        };
        RunInfoWire {
            run_id: self.id.clone(),
            tag: self.tag.clone(),
            script: self.script.clone(),
            cwd: self.cwd.clone(),
            started_at: self.started_at,
            source: self.source,
            gesture: self.gesture,
            outcome,
            exit_code,
            duration_ms,
            output,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }
}

#[derive(Default)]
struct Inner {
    next_seq: u64,
    runs: BTreeMap<u64, Run>,
    /// The operator connections that declared `run_command_ui`: the only
    /// place a run frame is ever sent.
    conns: HashMap<String, UnboundedSender<ServerMsg>>,
    shutting_down: bool,
}

impl Inner {
    fn send(&self, msg: ServerMsg) {
        for tx in self.conns.values() {
            // A closed channel is skipped.
            if !tx.is_closed() {
                let _ = tx.send(msg.clone());
            }
        }
    }

    fn find_mut(&mut self, id: &str) -> Option<&mut Run> {
        self.runs.values_mut().find(|r| r.id == id)
    }

    fn running_in(&self, tag: &str) -> usize {
        self.runs
            .values()
            .filter(|r| r.tag == tag && r.is_running())
            .count()
    }

    /// Keep at most `keep` finished runs of `tag`, dropping the oldest.
    fn trim_finished(&mut self, tag: &str, keep: usize) {
        let finished: Vec<u64> = self
            .runs
            .iter()
            .filter(|(_, r)| r.tag == tag && !r.is_running())
            .map(|(seq, _)| *seq)
            .collect();
        let excess = finished.len().saturating_sub(keep);
        for seq in finished.into_iter().take(excess) {
            self.runs.remove(&seq);
        }
    }

    /// Send every run's pending live output.
    fn flush_all(&mut self, max_frame: usize) {
        let ids: Vec<String> = self
            .runs
            .values()
            .filter(|r| r.is_running())
            .map(|r| r.id.clone())
            .collect();
        for id in ids {
            self.flush_live(&id, max_frame);
        }
    }

    /// Send a run's pending live output (and, once the live view is full,
    /// the count of lines it omits).
    fn flush_live(&mut self, id: &str, max_frame: usize) {
        let frames = {
            let Some(run) = self.find_mut(id) else {
                return;
            };
            let State::Running(a) = &mut run.state else {
                return;
            };
            let mut frames = Vec::new();
            loop {
                let cap = a.live.pending.len().min(max_frame.max(4));
                let mut take = decodable_prefix(&a.live.pending[..cap]);
                if take == 0 && a.live.closed {
                    // The view is over: no later byte completes a character.
                    take = cap;
                }
                let omitted = if a.live.closed {
                    a.buffer.lines_after_head()
                } else {
                    0
                };
                if take == 0 && omitted == a.live.last_omitted {
                    break;
                }
                let text = String::from_utf8_lossy(&a.live.pending[..take]).into_owned();
                a.live.pending.drain(..take);
                a.live.sent += take;
                a.live.last_omitted = omitted;
                frames.push(ServerMsg::RunCommandOutput {
                    run_id: id.to_string(),
                    text,
                    omitted_lines: omitted,
                });
                if a.live.pending.is_empty() {
                    break;
                }
            }
            a.live.last_flush = Instant::now();
            frames
        };
        for frame in frames {
            self.send(frame);
        }
    }
}

struct Shared {
    limits: RunLimits,
    shell: Shell,
    signals: SignalOps,
    audit: AuditLog,
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, event: AuditEvent) {
        if let Err(e) = self.audit.append(&event) {
            warn!("run audit append failed: {e}");
        }
    }
}

/// The runs of this daemon. Cheap to share: clones see the same runs.
#[derive(Clone)]
pub struct RunManager {
    shared: Arc<Shared>,
}

impl RunManager {
    pub fn new(audit: AuditLog, limits: RunLimits, shell: Shell, signals: SignalOps) -> Self {
        Self {
            shared: Arc::new(Shared {
                limits,
                shell,
                signals,
                audit,
                inner: Mutex::new(Inner::default()),
            }),
        }
    }

    pub fn limits(&self) -> &RunLimits {
        &self.shared.limits
    }

    /// Start `req` for the operator connection `conn_key`, which must have
    /// declared `run_command_ui`. `focus_known`: the focus exists in the local
    /// registry. Checks run in a fixed order and the first failure refuses.
    pub fn start(
        &self,
        _cap: &OperatorCap,
        conn_key: &str,
        focus_known: bool,
        req: RunStart,
    ) -> Result<String, RunRefusal> {
        let sh = &self.shared;
        let limits = &sh.limits;
        let mut inner = sh.lock();
        if !inner.conns.contains_key(conn_key) {
            return Err(RunRefusal::Forbidden);
        }
        if inner.shutting_down {
            return Err(RunRefusal::ShuttingDown);
        }
        if !focus_known {
            return Err(RunRefusal::UnknownFocus);
        }
        let cwd = super::resolve_cwd(req.cwd.as_deref())
            .map_err(|_| RunRefusal::InvalidWorkingDirectory)?;
        if req.script.trim().is_empty() {
            return Err(RunRefusal::EmptyCommand);
        }
        if req.script.len() > limits.max_script_bytes {
            return Err(RunRefusal::CommandTooLong);
        }
        if crate::approvals::guard::remote_shell_marker(&req.script).is_some()
            || req
                .script
                .lines()
                .any(|l| crate::approvals::guard::remote_shell_marker(l).is_some())
        {
            return Err(RunRefusal::RemoteShellCommand);
        }
        if inner.running_in(&req.tag) >= limits.per_focus {
            return Err(RunRefusal::LimitReached {
                per_focus: limits.per_focus,
            });
        }
        let id = Uuid::new_v4().to_string();
        // Nothing starts that cannot be audited: the line is written first.
        let started = AuditEvent::RunStarted {
            run_id: id.clone(),
            tag: req.audit_tag.clone(),
            gesture: req.gesture,
            source: req.source,
            sha256: sha256_hex(req.script.as_bytes()),
            bytes: req.script.len(),
            lines: req.script.lines().count(),
        };
        if let Err(e) = sh.audit.append(&started) {
            warn!("run not started, audit log unavailable: {e}");
            return Err(RunRefusal::AuditUnavailable);
        }

        let started_at = Utc::now();
        let seq = inner.next_seq;
        inner.next_seq += 1;
        let (wake_tx, wake_rx) = mpsc::channel();
        let spawned = process::spawn(
            &sh.shell.path(),
            &req.script,
            &cwd,
            sh.signals.clone(),
            wake_tx,
        );
        let mut run = Run {
            id: id.clone(),
            tag: req.tag.clone(),
            audit_tag: req.audit_tag.clone(),
            script: req.script.clone(),
            cwd: cwd.display().to_string(),
            started_at,
            source: req.source,
            gesture: req.gesture,
            state: State::Finished(Done {
                outcome: RunOutcome::CouldNotStart,
                exit_code: None,
                duration_ms: 0,
                output: RunOutputWire::default(),
            }),
        };
        let started_frame = ServerMsg::RunCommandStarted {
            run_id: id.clone(),
            client_request_id: req.client_request_id.clone(),
            tag: req.tag.clone(),
            script: req.script.clone(),
            cwd: run.cwd.clone(),
            started_at,
            source: req.source,
            gesture: req.gesture,
        };
        let spawned = match spawned {
            Ok(s) => s,
            Err(e) => {
                // The error names a path or errno, never output; it goes to
                // the daemon log without the command.
                warn!("run could not start: {e}");
                inner.runs.insert(seq, run);
                inner.send(started_frame);
                inner.send(ServerMsg::RunCommandFinished {
                    run_id: id.clone(),
                    outcome: RunOutcome::CouldNotStart,
                    exit_code: None,
                    duration_ms: 0,
                    output: RunOutputWire::default(),
                });
                inner.trim_finished(&req.tag, limits.kept_per_focus);
                drop(inner);
                sh.record(AuditEvent::RunFinished {
                    run_id: id.clone(),
                    tag: req.audit_tag,
                    outcome: RunOutcome::CouldNotStart,
                    exit_code: None,
                    duration_ms: 0,
                    output_bytes: 0,
                    output_lines: 0,
                });
                return Ok(id);
            }
        };
        let process::Spawned {
            proc,
            child,
            reader,
        } = spawned;
        let proc = Arc::new(proc);
        run.state = State::Running(Box::new(Active {
            proc: Arc::clone(&proc),
            buffer: OutputBuffer::new(limits.max_lines, limits.max_bytes),
            live: Live {
                pending: Vec::new(),
                sent: 0,
                budget: limits.max_bytes / 2,
                closed: false,
                last_flush: Instant::now(),
                last_omitted: 0,
            },
            stop: None,
            interrupted_at: None,
            killed: false,
            started: Instant::now(),
        }));
        inner.runs.insert(seq, run);
        inner.send(started_frame);
        drop(inner);

        spawn_threads(&self.shared, id.clone(), proc, child, reader, wake_rx);
        Ok(id)
    }

    /// Stop a running command: SIGINT to its group, SIGKILL after the grace.
    /// A run that is not running (or unknown) changes nothing.
    pub fn stop(&self, _cap: &OperatorCap, run_id: &str) -> bool {
        let mut inner = self.shared.lock();
        let Some(run) = inner.find_mut(run_id) else {
            return false;
        };
        let State::Running(a) = &mut run.state else {
            return false;
        };
        a.stop.get_or_insert(StopKind::User);
        a.proc.wake();
        true
    }

    /// An operator connection that declared `run_command_ui` is here: it gets
    /// every run (running and finished) once, and every frame from now on.
    pub fn attach_conn(&self, conn_key: &str, tx: UnboundedSender<ServerMsg>) {
        let max_frame = self.shared.limits.max_frame_bytes;
        let mut inner = self.shared.lock();
        if inner.conns.contains_key(conn_key) {
            return;
        }
        // What others have not been sent yet would arrive twice here.
        inner.flush_all(max_frame);
        let runs: Vec<RunInfoWire> = inner.runs.values().map(Run::info).collect();
        let _ = tx.send(ServerMsg::RunCommandSnapshot { runs });
        inner.conns.insert(conn_key.to_string(), tx);
    }

    /// The connection is gone (or no longer declares `run_command_ui`). When
    /// it was the last, every finished record goes (the app was quit); running
    /// ones stay and are in the next connection's snapshot.
    pub fn detach_conn(&self, conn_key: &str) {
        let mut inner = self.shared.lock();
        if inner.conns.remove(conn_key).is_some() && inner.conns.is_empty() {
            inner.runs.retain(|_, r| r.is_running());
        }
    }

    pub fn has_conn(&self, conn_key: &str) -> bool {
        self.shared.lock().conns.contains_key(conn_key)
    }

    /// Every run, as a connection that declares `run_command_ui` is shown them.
    pub fn snapshot(&self) -> Vec<RunInfoWire> {
        self.shared.lock().runs.values().map(Run::info).collect()
    }

    /// Daemon shutdown: SIGHUP every run's group, SIGKILL what is still there
    /// after the grace, and wait for the shells to be reaped.
    pub fn shutdown(&self) {
        let procs: Vec<Arc<Proc>> = {
            let mut inner = self.shared.lock();
            inner.shutting_down = true;
            inner
                .runs
                .values_mut()
                .filter_map(|r| match &mut r.state {
                    State::Running(a) => {
                        a.stop.get_or_insert(StopKind::Shutdown);
                        // The ticker must not interrupt it again.
                        a.interrupted_at.get_or_insert_with(Instant::now);
                        Some(Arc::clone(&a.proc))
                    }
                    State::Finished(_) => None,
                })
                .collect()
        };
        for p in &procs {
            p.signal(libc::SIGHUP);
        }
        let wait_for = |until: Instant, procs: &[Arc<Proc>]| {
            while Instant::now() < until && procs.iter().any(|p| !p.is_reaped()) {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(Instant::now() + self.shared.limits.shutdown_grace, &procs);
        for p in procs.iter().filter(|p| !p.is_reaped()) {
            p.signal(libc::SIGKILL);
        }
        wait_for(Instant::now() + Duration::from_secs(2), &procs);
    }
}

fn spawn_threads(
    shared: &Arc<Shared>,
    id: String,
    proc: Arc<Proc>,
    mut child: std::process::Child,
    mut reader: std::io::PipeReader,
    wake_rx: mpsc::Receiver<()>,
) {
    let (done_tx, done_rx) = mpsc::channel::<()>();

    // Reader.
    let for_reader = Arc::clone(shared);
    let reader_id = id.clone();
    let spawned = std::thread::Builder::new()
        .name("run-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => on_output(&for_reader, &reader_id, &buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = done_tx.send(());
        });
    let reader_ok = spawned.is_ok();

    // Waiter: reaps the shell, then finishes the record.
    let for_waiter = Arc::clone(shared);
    let waiter_id = id.clone();
    let waiter_proc = Arc::clone(&proc);
    let waiter = std::thread::Builder::new()
        .name("run-waiter".into())
        .spawn(move || {
            let code = waiter_proc.wait_and_reap(&mut child);
            if reader_ok {
                let _ = done_rx.recv_timeout(DRAIN_WAIT);
            }
            finish(&for_waiter, &waiter_id, code);
            waiter_proc.wake();
        });

    // Ticker: live flushes, stop, timeout.
    let for_ticker = Arc::clone(shared);
    let ticker_id = id.clone();
    let ticker = std::thread::Builder::new()
        .name("run-ticker".into())
        .spawn(move || tick_loop(&for_ticker, &ticker_id, &proc, &wake_rx));

    if !reader_ok || waiter.is_err() || ticker.is_err() {
        // Without its threads the run cannot be watched: end it.
        warn!("run threads could not start; killing the run");
        let inner = shared.lock();
        if let Some(r) = inner.runs.values().find(|r| r.id == id) {
            if let State::Running(a) = &r.state {
                a.proc.signal(libc::SIGKILL);
            }
        }
    }
}

fn on_output(shared: &Arc<Shared>, id: &str, bytes: &[u8]) {
    let max_frame = shared.limits.max_frame_bytes;
    let mut inner = shared.lock();
    let Some(run) = inner.find_mut(id) else {
        return;
    };
    let State::Running(a) = &mut run.state else {
        return;
    };
    a.buffer.push(bytes);
    if !a.live.closed {
        let room = a
            .live
            .budget
            .saturating_sub(a.live.sent + a.live.pending.len());
        let take = bytes.len().min(room);
        a.live.pending.extend_from_slice(&bytes[..take]);
        if a.buffer.head_full() || take < bytes.len() || room == take {
            a.live.closed = true;
        }
    }
    if a.live.pending.len() >= max_frame {
        inner.flush_live(id, max_frame);
    }
}

fn tick_loop(shared: &Arc<Shared>, id: &str, proc: &Arc<Proc>, wake: &mpsc::Receiver<()>) {
    let limits = &shared.limits;
    loop {
        let wait = {
            let mut inner = shared.lock();
            let max_frame = limits.max_frame_bytes;
            let now = Instant::now();
            let Some(run) = inner.find_mut(id) else {
                return;
            };
            let State::Running(a) = &mut run.state else {
                return;
            };
            if a.stop.is_none() && now.duration_since(a.started) >= limits.timeout {
                a.stop = Some(StopKind::TimedOut);
            }
            if a.stop.is_some() && a.interrupted_at.is_none() {
                a.interrupted_at = Some(now);
                proc.signal(libc::SIGINT);
            }
            if let Some(at) = a.interrupted_at {
                if !a.killed && now.duration_since(at) >= limits.stop_grace {
                    a.killed = true;
                    proc.signal(libc::SIGKILL);
                }
            }
            let mut wait = limits.flush_every;
            if a.stop.is_none() {
                wait = wait.min(limits.timeout.saturating_sub(now.duration_since(a.started)));
            }
            if let (Some(at), false) = (a.interrupted_at, a.killed) {
                wait = wait.min(limits.stop_grace.saturating_sub(now.duration_since(at)));
            }
            let due = now.duration_since(a.live.last_flush) >= limits.flush_every;
            let has_news = !a.live.pending.is_empty()
                || (a.live.closed && a.buffer.lines_after_head() != a.live.last_omitted);
            if due && has_news {
                inner.flush_live(id, max_frame);
            }
            wait.max(Duration::from_millis(1))
        };
        match wake.recv_timeout(wait) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The shell was reaped and its output drained: turn the run into a record.
fn finish(shared: &Arc<Shared>, id: &str, code: Option<i32>) {
    let limits = &shared.limits;
    let audit = {
        let mut inner = shared.lock();
        let Some(seq) = inner
            .runs
            .iter()
            .find(|(_, r)| r.id == id)
            .map(|(seq, _)| *seq)
        else {
            return;
        };
        let run = inner.runs.get_mut(&seq).expect("run found above");
        let State::Running(a) = &mut run.state else {
            return;
        };
        a.buffer.finish();
        let outcome = match a.stop {
            None => RunOutcome::Exit,
            Some(StopKind::User | StopKind::Shutdown) => RunOutcome::Stopped,
            Some(StopKind::TimedOut) => RunOutcome::TimedOut,
        };
        let duration_ms = u64::try_from(a.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let output = a.buffer.wire();
        let audit = AuditEvent::RunFinished {
            run_id: id.to_string(),
            tag: run.audit_tag.clone(),
            outcome,
            exit_code: code,
            duration_ms,
            output_bytes: a.buffer.raw_bytes(),
            output_lines: a.buffer.lines(),
        };
        let tag = run.tag.clone();
        run.state = State::Finished(Done {
            outcome,
            exit_code: code,
            duration_ms,
            output: output.clone(),
        });
        inner.send(ServerMsg::RunCommandFinished {
            run_id: id.to_string(),
            outcome,
            exit_code: code,
            duration_ms,
            output,
        });
        inner.trim_finished(&tag, limits.kept_per_focus);
        audit
    };
    shared.record(audit);
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
