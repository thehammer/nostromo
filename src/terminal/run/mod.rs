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
//! Threads per run: a **reader** (pipe to the sanitiser and the output buffer),
//! a **waiter** (waits for the shell without reaping it, reaps under the signal
//! lock, then finishes the record) and a **ticker** (live flushes, stop and
//! timeout).
//!
//! **What Stop and the timeout reach.** The shell and its process group. A
//! process that deliberately leaves the group (`setsid`, a double fork) is not
//! followed, exactly as in a terminal. Once the shell is reaped and the drain
//! wait has passed the reader lets go of the pipe, so such a process holding
//! it costs no thread and no descriptor (see `process::spawn`).
//!
//! **What leaves the runner.** Output is sanitised first ([`sanitize`]); the
//! byte counts and the caps apply to the clean text. Every frame is checked
//! against [`RunLimits::frame_budget`] by its encoded size; a frame that would
//! not fit is replaced by a small `RunCommandRunError` naming the run, never
//! dropped silently. The reconnect snapshot is one bounded frame per run.

mod audit_close;
mod output;
mod process;
mod sanitize;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;
use uuid::Uuid;

use super::access::OperatorCap;
use super::audit::{AuditEvent, AuditLog};
use super::session::SignalOps;
use crate::ipc::orphans::ChildLedger;
use crate::ipc::protocol::{
    RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg, MAX_FRAME_LEN,
};
use output::{decodable_prefix, line_cap, OutputBuffer};
use process::Proc;
use sanitize::Sanitizer;

pub use audit_close::close_unfinished_runs;

/// How long the waiter lets the reader drain once the shell has exited.
const DRAIN_WAIT: Duration = Duration::from_secs(1);
/// Bytes per read of the output pipe.
const READ_CHUNK: usize = 8 * 1024;
/// How often the reader looks up from an idle pipe to see if it was let go.
const READER_POLL_MS: i32 = 50;
/// What a frame's encoded size may be below [`MAX_FRAME_LEN`]: room for the
/// fields that are not text and for the framing.
const FRAME_MARGIN: usize = 64 * 1024;
/// The `code` of a `RunCommandRunError` for a frame that would not fit.
pub const FRAME_TOO_LARGE: &str = "frame_too_large";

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
    /// The most bytes of text and output all runs hold together (every focus).
    /// When a run starts or finishes and the total is over this, the oldest
    /// FINISHED runs are dropped until it is not; a running run never is.
    pub total_bytes: usize,
    /// The most bytes a run frame's encoded JSON may take. Under
    /// [`MAX_FRAME_LEN`], which the connection enforces by dropping.
    pub frame_budget: usize,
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
            total_bytes: 64 * 1024 * 1024,
            frame_budget: MAX_FRAME_LEN - FRAME_MARGIN,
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
    /// The offer a `source: offer` run starts from (its `script` and `cwd` are
    /// the offer's stored ones).
    pub offer_id: Option<String>,
    /// The offer an edited run started as (audited; the run is `typed`).
    pub edited_from_offer: Option<String>,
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
    /// The offer is not live (the state, or `unknown`: no such offer of this
    /// focus).
    OfferNotLive(&'static str),
    /// The stored text does not hash to what the app displayed.
    OfferChanged,
    /// Less than a second since the card could be seen.
    OfferTooNew,
    /// More than a card shows in full (more than 6 lines, or a line of more
    /// than 200 characters): it runs only through the review gesture.
    OfferNeedsReview,
    /// An offer is run only by ⌘+click or the review gesture, never `modal`.
    OfferWrongGesture,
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
            Self::OfferNotLive(_) => "offer_not_live",
            Self::OfferChanged => "offer_changed",
            Self::OfferTooNew => "offer_too_new",
            Self::OfferNeedsReview => "offer_needs_review",
            Self::OfferWrongGesture => "offer_wrong_gesture",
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
                "This command matches the list of container-shell helpers Nostromo reminds you \
                 about (aws ecs execute-command, aws ssm start-session, the session-manager \
                 plugin, the ecs_connect helpers, a command word built from expansions). It is \
                 a reminder of your own rule, not a security control: open a terminal for these."
                    .into()
            }
            Self::LimitReached { per_focus } => {
                format!("{per_focus} commands are already running in this focus")
            }
            Self::AuditUnavailable => "The audit log is unavailable, so nothing was run.".into(),
            Self::ShuttingDown => "The daemon is stopping.".into(),
            Self::OfferNotLive(state) => format!("That offer is not live (state: {state})."),
            Self::OfferChanged => {
                "The offered command is not the one that was shown; nothing was run.".into()
            }
            Self::OfferTooNew => "That offer appeared a moment ago; try again.".into(),
            Self::OfferNeedsReview => {
                "That offer is longer than a card shows in full; review it before running.".into()
            }
            Self::OfferWrongGesture => {
                "An offered command runs from its card (click or review), not from Run Command."
                    .into()
            }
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
    /// Raw output becomes clean text here, once, before anything else sees it.
    sanitizer: Sanitizer,
    buffer: OutputBuffer,
    live: Live,
    stop: Option<StopKind>,
    interrupted_at: Option<Instant>,
    killed: bool,
    started: Instant,
}

/// What of the output the live view still shows.
struct Live {
    /// Clean text (valid UTF-8) not yet sent.
    pending: Vec<u8>,
    sent: usize,
    budget: usize,
    /// The view is full: only a count of omitted lines goes on.
    closed: bool,
    last_flush: Instant,
    last_omitted: u64,
}

struct Done {
    /// Which finish this was (oldest first): the order the memory cap evicts.
    finished_seq: u64,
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

    /// Bytes this record holds, as the memory cap counts them.
    fn retained_bytes(&self) -> usize {
        let output = match &self.state {
            State::Running(a) => a.buffer.held_bytes() + a.live.pending.len(),
            State::Finished(d) => d.output.head.len() + d.output.tail.len(),
        };
        self.script.len() + self.cwd.len() + self.tag.len() + output
    }
}

#[derive(Default)]
struct Inner {
    next_seq: u64,
    next_finished: u64,
    /// See [`RunLimits::frame_budget`].
    frame_budget: usize,
    runs: BTreeMap<u64, Run>,
    /// The operator connections that declared `run_command_ui`: the only
    /// place a run frame is ever sent.
    conns: HashMap<String, UnboundedSender<ServerMsg>>,
    shutting_down: bool,
}

impl Inner {
    fn send(&self, msg: ServerMsg) {
        let msg = within_budget(msg, self.frame_budget);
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

    /// Drop the oldest FINISHED runs (all focuses) until the records hold at
    /// most `limit` bytes. A running run is never dropped, so the total can
    /// stay over `limit` while runs are in progress.
    fn enforce_total(&mut self, limit: usize) {
        let mut total: usize = self.runs.values().map(Run::retained_bytes).sum();
        if total <= limit {
            return;
        }
        let mut finished: Vec<(u64, u64)> = self
            .runs
            .iter()
            .filter_map(|(seq, r)| match &r.state {
                State::Finished(d) => Some((d.finished_seq, *seq)),
                State::Running(_) => None,
            })
            .collect();
        finished.sort_unstable();
        for (_, seq) in finished {
            if total <= limit {
                break;
            }
            if let Some(run) = self.runs.remove(&seq) {
                total -= run.retained_bytes();
            }
        }
    }

    fn next_finished_seq(&mut self) -> u64 {
        self.next_finished += 1;
        self.next_finished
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
                // The pending text is clean UTF-8: cut a frame between characters.
                let cap = a.live.pending.len().min(max_frame.max(4));
                let take = decodable_prefix(&a.live.pending[..cap]);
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
    /// The orphan ledger every run is in from spawn to reap (set once at daemon
    /// start; unset in tests that do not look at it).
    ledger: OnceLock<Arc<ChildLedger>>,
    inner: Mutex<Inner>,
    /// Output readers still running (see `process::spawn`: one per run until
    /// its pipe is let go).
    readers: AtomicUsize,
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
                shell,
                signals,
                audit,
                ledger: OnceLock::new(),
                inner: Mutex::new(Inner {
                    frame_budget: limits.frame_budget,
                    ..Inner::default()
                }),
                readers: AtomicUsize::new(0),
                limits,
            }),
        }
    }

    /// Register every run from now on in `ledger` (once; call before any run
    /// can start). A run is in it from its spawn, under the lock that
    /// registers the run, until its shell is reaped.
    pub fn set_ledger(&self, ledger: Arc<ChildLedger>) {
        let _ = self.shared.ledger.set(ledger);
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
            offer_id: req.offer_id.clone(),
            edited_from_offer: req.edited_from_offer.clone(),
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
            sh.ledger.get().cloned(),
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
                finished_seq: inner.next_finished_seq(),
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
                inner.enforce_total(limits.total_bytes);
                drop(inner);
                sh.record(AuditEvent::RunFinished {
                    run_id: id.clone(),
                    tag: req.audit_tag,
                    outcome: RunOutcome::CouldNotStart.into(),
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
            sanitizer: Sanitizer::new(line_cap(limits.max_bytes)),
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
        inner.enforce_total(limits.total_bytes);
        drop(inner);

        spawn_threads(&self.shared, id.clone(), proc, child, reader, wake_rx);
        Ok(id)
    }

    /// Stop a running command: SIGINT to its group, SIGKILL after the grace.
    /// Like `start`, only from a connection that declared `run_command_ui`.
    /// A run that is not running (or unknown) changes nothing.
    pub fn stop(&self, _cap: &OperatorCap, conn_key: &str, run_id: &str) -> bool {
        let mut inner = self.shared.lock();
        if !inner.conns.contains_key(conn_key) {
            return false;
        }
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
    /// every run (running and finished) once, then every frame from now on.
    ///
    /// The snapshot is `RunCommandSnapshotBegin {runs}`, then exactly `runs`
    /// frames (running runs first, so Stop is there at once; then finished
    /// ones, oldest first), each one run whole as a `RunCommandSnapshotRun`, or,
    /// for a run whose frame would not fit [`RunLimits::frame_budget`], a small
    /// `RunCommandRunError` naming it; then `RunCommandSnapshotEnd`. All of it
    /// is queued under the lock before the connection can receive any live
    /// frame, so nothing is interleaved.
    pub fn attach_conn(&self, conn_key: &str, tx: UnboundedSender<ServerMsg>) {
        let max_frame = self.shared.limits.max_frame_bytes;
        let mut inner = self.shared.lock();
        if inner.conns.contains_key(conn_key) {
            return;
        }
        // What others have not been sent yet would arrive twice here.
        inner.flush_all(max_frame);
        let budget = inner.frame_budget;
        let running = inner.runs.values().filter(|r| r.is_running());
        let finished = inner.runs.values().filter(|r| !r.is_running());
        let order: Vec<&Run> = running.chain(finished).collect();
        let _ = tx.send(ServerMsg::RunCommandSnapshotBegin {
            runs: order.len() as u64,
        });
        let (mut delivered, mut failed) = (0u64, 0u64);
        for run in order {
            let frame = within_budget(ServerMsg::RunCommandSnapshotRun { run: run.info() }, budget);
            match frame {
                ServerMsg::RunCommandSnapshotRun { .. } => delivered += 1,
                _ => failed += 1,
            }
            let _ = tx.send(frame);
        }
        let _ = tx.send(ServerMsg::RunCommandSnapshotEnd { delivered, failed });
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

    /// Every run (tests: what the records hold now).
    #[cfg(any(test, feature = "test-support"))]
    pub fn snapshot(&self) -> Vec<RunInfoWire> {
        self.shared.lock().runs.values().map(Run::info).collect()
    }

    /// Output readers still running (tests: none is left once a run's pipe is
    /// let go).
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_readers(&self) -> usize {
        self.shared.readers.load(Ordering::SeqCst)
    }

    /// Daemon shutdown: SIGHUP every run's group, SIGKILL what is still there
    /// after the grace, and wait for the shells to be reaped, for up to 2 s
    /// after the SIGKILL (a shell that is still not reaped by then, stuck in
    /// the kernel, is given up on: shutdown returns without it, and its ledger
    /// record stays for the next start's sweep). When every shell was reaped
    /// the ledger file is removed.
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
        if procs.iter().all(|p| p.is_reaped()) {
            if let Some(ledger) = self.shared.ledger.get() {
                ledger.clear();
            }
        }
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
    // Set by the waiter when the drain wait passed with the pipe still held
    // (by a process that left the group): the reader lets go.
    let abandon = Arc::new(AtomicBool::new(false));

    // Reader.
    let for_reader = Arc::clone(shared);
    let reader_id = id.clone();
    let reader_abandon = Arc::clone(&abandon);
    for_reader.readers.fetch_add(1, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name("run-reader".into())
        .spawn(move || {
            let _alive = ReaderGuard(Arc::clone(&for_reader));
            let mut buf = vec![0u8; READ_CHUNK];
            while !reader_abandon.load(Ordering::SeqCst) {
                match process::read_some(&mut reader, &mut buf, READER_POLL_MS) {
                    Ok(process::Read1::Data(n)) => on_output(&for_reader, &reader_id, &buf[..n]),
                    Ok(process::Read1::Idle) => {}
                    Ok(process::Read1::Eof) | Err(_) => break,
                }
            }
            // Leaving drops `reader`: our end of the pipe is closed.
            let _ = done_tx.send(());
        });
    let reader_ok = spawned.is_ok();
    if !reader_ok {
        shared.readers.fetch_sub(1, Ordering::SeqCst);
    }

    // Waiter: reaps the shell, then finishes the record.
    let for_waiter = Arc::clone(shared);
    let waiter_id = id.clone();
    let waiter_proc = Arc::clone(&proc);
    let waiter = std::thread::Builder::new()
        .name("run-waiter".into())
        .spawn(move || {
            let code = waiter_proc.wait_and_reap(&mut child);
            if reader_ok && done_rx.recv_timeout(DRAIN_WAIT).is_err() {
                abandon.store(true, Ordering::SeqCst);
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
                // No waiter will reap it: the ledger must not keep a group the
                // daemon has already killed.
                a.proc.leave_ledger();
            }
        }
    }
}

/// Counts a reader thread while it lives.
struct ReaderGuard(Arc<Shared>);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.readers.fetch_sub(1, Ordering::SeqCst);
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
    // Everything past here, the live view included, sees clean text only.
    let clean = a.sanitizer.push(bytes);
    let bytes = clean.as_bytes();
    a.buffer.push(bytes);
    if !a.live.closed {
        let room = a
            .live
            .budget
            .saturating_sub(a.live.sent + a.live.pending.len());
        // Cut between characters: the live view is text.
        let take = decodable_prefix(&bytes[..bytes.len().min(room)]);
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
        let finished_seq = inner.next_finished_seq();
        let run = inner.runs.get_mut(&seq).expect("run found above");
        let State::Running(a) = &mut run.state else {
            return;
        };
        let rest = a.sanitizer.finish();
        a.buffer.push(rest.as_bytes());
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
            outcome: outcome.into(),
            exit_code: code,
            duration_ms,
            output_bytes: a.buffer.raw_bytes(),
            output_lines: a.buffer.lines(),
        };
        let tag = run.tag.clone();
        run.state = State::Finished(Done {
            finished_seq,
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
        inner.enforce_total(limits.total_bytes);
        audit
    };
    shared.record(audit);
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// `msg`, or, when its encoded JSON could be over `budget`, a small
/// `RunCommandRunError` naming the run: a run frame is never left to the
/// connection's silent drop. The size is the text's exact encoded length (a
/// control byte costs six, a quote or a newline two) plus a fixed allowance
/// for the other fields, so nothing is serialised to check it.
fn within_budget(msg: ServerMsg, budget: usize) -> ServerMsg {
    let (run_id, size) = match &msg {
        ServerMsg::RunCommandStarted {
            run_id,
            tag,
            script,
            cwd,
            ..
        } => (run_id, json_len(tag) + json_len(script) + json_len(cwd)),
        ServerMsg::RunCommandOutput { run_id, text, .. } => (run_id, json_len(text)),
        ServerMsg::RunCommandFinished { run_id, output, .. } => {
            (run_id, json_len(&output.head) + json_len(&output.tail))
        }
        ServerMsg::RunCommandSnapshotRun { run } => (&run.run_id, run_info_len(run)),
        _ => return msg,
    };
    if size + FRAME_OTHER_FIELDS <= budget {
        return msg;
    }
    warn!(run_id = %run_id, "run frame over the frame budget; sending an error frame");
    ServerMsg::RunCommandRunError {
        run_id: run_id.clone(),
        code: FRAME_TOO_LARGE.into(),
    }
}

/// What the fields of a run frame that are not the text can take, encoded:
/// ids, the timestamp, the enums, the counts and the keys.
const FRAME_OTHER_FIELDS: usize = 4 * 1024;

fn run_info_len(run: &RunInfoWire) -> usize {
    json_len(&run.run_id)
        + json_len(&run.tag)
        + json_len(&run.script)
        + json_len(&run.cwd)
        + json_len(&run.output.head)
        + json_len(&run.output.tail)
}

/// The bytes `s` takes as a JSON string's content (`serde_json`): a quote, a
/// backslash and `\n \r \t \b \f` take two, any other control character
/// six, everything else (non-ASCII included) its own length.
pub fn json_len(s: &str) -> usize {
    s.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}
