//! The tunnel watcher (G2w): the daemon kills SSM/ECS sessions an agent
//! started outside the broker.
//!
//! The production-shell guard reads the text of each tool call, so a sourced
//! shell function whose body runs `aws ssm start-session` opens a tunnel it
//! never sees. The watcher closes that by behaviour. Every
//! [`POLL_INTERVAL`] it reads one process snapshot (argv only for the few
//! processes whose executable name [`is_candidate`]) and, for each process
//! that [`match_tunnel`] recognises:
//!
//! 1. **sanctioned** (left alone) when it or an ancestor is a child in the
//!    broker's live ledger, or it is in such a child's process group and
//!    nothing ties it to an agent session (step 2);
//! 2. else **attributed**: `ancestry` when an ancestor is a live agent
//!    session's `claude`; else `env_marker` when its environment carries
//!    [`AGENT_SESSION_ENV`] equal to a live session's tag; else `none`;
//! 3. **acted on** under the [`effective_mode`]: `enforce` kills an attributed
//!    process (its process group, or only the process when the group is the
//!    daemon's own, pid 0 or 1, a broker tunnel's, or holds a live agent
//!    session's `claude`), except an `env_marker` one that has a controlling
//!    terminal (agent processes have none: that is a terminal the operator
//!    opened, inheriting the marker from a tmux server or the like). Right
//!    before the signal the process's group, executable and start time are
//!    read again; any change and nothing is signalled (`vanished`). The kill
//!    is audited `killed` only when the signal was delivered, else
//!    `kill_failed` with the closed error class. Everything else is audited
//!    `seen` and never killed. With no valid policy the mode is `observe`;
//!    `watcher = "none"` reads nothing at all.
//!
//! Every action is audited; the operator connections that declared
//! `env_tunnel_confirm` get a [`ServerMsg::EnvTunnelUnsanctioned`], at most
//! one per focus per [`NOTICE_WINDOW`] (the next one carries the count).
//!
//! Each process is acted on once (forgotten when it leaves the table, so a
//! reused pid is judged afresh). The audit and the daemon log hold closed
//! facts only: the kind, the attribution, the action and the focus tag; never
//! a pid, an argv, a path or a host. Of a process's environment only
//! [`AGENT_SESSION_ENV`] is read, and nothing else of it is kept.
//!
//! See `docs/environment-access.md` ("The tunnel watcher").

use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::broker::AuditSink;
use super::policy::WatcherMode;
use crate::approvals::audit::{Entry, Event};
use crate::ipc::protocol::ServerMsg;

/// How often the process table is read.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// At most one notice per focus in this long; the next carries the count.
pub const NOTICE_WINDOW: Duration = Duration::from_secs(30);

/// The variable every agent session's `claude` is spawned with: its focus tag.
pub const AGENT_SESSION_ENV: &str = "NOSTROMO_AGENT_SESSION";

/// How many parents are walked for ancestry and sanction (a loop guard; real
/// trees are far shallower).
pub const MAX_DEPTH: usize = 64;

// ── what is seen ─────────────────────────────────────────────────────────────

/// One process of a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    /// The kernel's short name of the executable (macOS `p_name`, Linux
    /// `comm`): what the cheap first pass looks at.
    pub comm: String,
    /// Whether it has a controlling terminal.
    pub tty: bool,
    /// When it started, in platform units: equal for the same process, and
    /// different for a later process that reuses the pid.
    pub start: u64,
    /// argv joined by spaces: read only when [`is_candidate`]`(comm)`, empty
    /// otherwise.
    pub args: String,
}

impl ProcessRow {
    /// A row whose `comm` is the basename of `args`' first word, with no
    /// controlling terminal and start time 0.
    pub fn new(pid: u32, ppid: u32, pgid: u32, args: &str) -> Self {
        let comm = args.split_whitespace().next().map_or("", basename);
        Self {
            pid,
            ppid,
            pgid,
            comm: comm.to_owned(),
            tty: false,
            start: 0,
            args: args.to_owned(),
        }
    }

    pub fn with_tty(mut self, tty: bool) -> Self {
        self.tty = tty;
        self
    }

    pub fn with_comm(mut self, comm: &str) -> Self {
        self.comm = comm.to_owned();
        self
    }

    pub fn with_start(mut self, start: u64) -> Self {
        self.start = start;
        self
    }

    /// What must still hold right before it is signalled.
    pub fn identity(&self) -> ProcIdentity {
        ProcIdentity {
            pgid: self.pgid,
            comm: self.comm.clone(),
            start: self.start,
        }
    }
}

/// A process's group, executable and start time: re-read right before a
/// signal and compared with the snapshot it was judged on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcIdentity {
    pub pgid: u32,
    pub comm: String,
    pub start: u64,
}

/// What kind of tunnel process matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    /// The executable is `session-manager-plugin`.
    SessionManagerPlugin,
    /// The AWS CLI running `ssm … start-session`.
    SsmStartSession,
    /// The AWS CLI running `ecs … execute-command`.
    EcsExecuteCommand,
    /// The AWS CLI running `ecs … run-task`.
    EcsRunTask,
}

impl TunnelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionManagerPlugin => "session_manager_plugin",
            Self::SsmStartSession => "ssm_start_session",
            Self::EcsExecuteCommand => "ecs_execute_command",
            Self::EcsRunTask => "ecs_run_task",
        }
    }
}

/// How an unsanctioned tunnel was tied to an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    /// An ancestor is a live agent session's `claude`.
    Ancestry,
    /// Its environment names a live agent session.
    EnvMarker,
    /// Neither: treated as the operator's own.
    None,
}

impl Attribution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ancestry => "ancestry",
            Self::EnvMarker => "env_marker",
            Self::None => "none",
        }
    }
}

/// What the watcher did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatcherAction {
    /// The signal was delivered.
    Killed,
    /// Reported and left running.
    Seen,
    /// The signal failed (see [`KillError`]).
    KillFailed,
    /// Gone or changed between the snapshot and the signal: nothing sent.
    Vanished,
}

impl WatcherAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Seen => "seen",
            Self::KillFailed => "kill_failed",
            Self::Vanished => "vanished",
        }
    }
}

/// Why a signal failed, as a closed word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KillError {
    /// `ESRCH`: it was gone.
    NoSuchProcess,
    /// `EPERM`: another user's process.
    NotPermitted,
    /// Out of reach by rule (pid 0 or 1, the daemon's own group): not tried.
    Refused,
    /// Anything else.
    Other,
}

impl KillError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSuchProcess => "no_such_process",
            Self::NotPermitted => "not_permitted",
            Self::Refused => "refused",
            Self::Other => "other",
        }
    }

    /// The class of an error from [`crate::ipc::orphans::Target::try_signal`].
    pub fn from_io(e: &std::io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::ESRCH) => Self::NoSuchProcess,
            Some(libc::EPERM) => Self::NotPermitted,
            None if e.kind() == std::io::ErrorKind::InvalidInput => Self::Refused,
            _ => Self::Other,
        }
    }
}

/// One process the watcher acted on in a poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub pid: u32,
    pub kind: TunnelKind,
    pub attribution: Attribution,
    pub focus_tag: Option<String>,
    pub action: WatcherAction,
    /// Why the signal failed, when `action` is `kill_failed`.
    pub error: Option<KillError>,
}

// ── which mode ───────────────────────────────────────────────────────────────

/// Where the effective mode came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeOrigin {
    /// The loaded policy's `watcher` key (absent: `enforce`).
    Policy,
    /// No valid policy (absent, unreadable or rejected): `observe`.
    NoPolicy,
    /// The daemon runs no watcher (it could not open its audit log).
    NotRunning,
}

impl ModeOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Policy => "policy",
            Self::NoPolicy => "no_policy",
            Self::NotRunning => "not_running",
        }
    }
}

/// What the watcher does now, and why: closed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherStatus {
    pub mode: WatcherMode,
    pub source: ModeOrigin,
}

impl WatcherStatus {
    /// The daemon has no watcher at all.
    pub const NOT_RUNNING: WatcherStatus = WatcherStatus {
        mode: WatcherMode::Off,
        source: ModeOrigin::NotRunning,
    };
}

/// The mode the watcher runs in: the policy's when one is loaded, `observe`
/// when there is none (so installing the daemon never starts killing before
/// an operator has written a policy).
pub fn effective_mode(policy: Option<WatcherMode>) -> WatcherMode {
    policy.unwrap_or(WatcherMode::Observe)
}

/// [`effective_mode`] with where it came from.
pub fn watcher_status(policy: Option<WatcherMode>) -> WatcherStatus {
    WatcherStatus {
        mode: effective_mode(policy),
        source: if policy.is_some() {
            ModeOrigin::Policy
        } else {
            ModeOrigin::NoPolicy
        },
    }
}

/// `serde` default for a notice's `count`.
pub fn one() -> u32 {
    1
}

/// `serde`: leave a `count` of 1 out of the frame.
pub fn is_one(n: &u32) -> bool {
    *n == 1
}

/// Is `args` (argv joined by spaces) a tunnel process, and which kind?
///
/// The executable's basename is `session-manager-plugin`; or it is `aws` /
/// `aws2`, or `python*` running the AWS CLI (`-m awscli`, a script named
/// `aws` / `aws2`, or `-c` code that names `awscli`), and the CLI's arguments
/// hold `ssm` then `start-session`, or `ecs` then `execute-command` or
/// `run-task`.
pub fn match_tunnel(args: &str) -> Option<TunnelKind> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let (&exe, rest) = words.split_first()?;
    let name = basename(exe);
    if name == "session-manager-plugin" {
        return Some(TunnelKind::SessionManagerPlugin);
    }
    aws_operation(aws_cli_args(name, rest)?)
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_aws(name: &str) -> bool {
    name == "aws" || name == "aws2"
}

/// The AWS CLI's own arguments when `name rest…` runs it: `aws …`, or
/// `python* [options] (-m awscli | <path>/aws) …`.
fn aws_cli_args<'a>(name: &str, rest: &'a [&'a str]) -> Option<&'a [&'a str]> {
    if is_aws(name) {
        return Some(rest);
    }
    if !name.to_ascii_lowercase().starts_with("python") {
        return None;
    }
    let mut i = 0;
    while let Some(&word) = rest.get(i) {
        match word {
            "-m" => return (rest.get(i + 1) == Some(&"awscli")).then(|| &rest[i + 2..]),
            // A module other than awscli is not the CLI.
            w if w.starts_with("-m") => return (w == "-mawscli").then(|| &rest[i + 1..]),
            // `-c` runs a command string: the CLI when the code loads awscli
            // (`ps` has joined argv, so the code's end is not known: all the
            // rest is searched).
            w if w.starts_with("-c") => {
                return rest[i..]
                    .iter()
                    .any(|w| w.contains("awscli"))
                    .then(|| &rest[i..])
            }
            // Options that take a value.
            "-W" | "-X" => i += 2,
            w if w.starts_with('-') => i += 1,
            w => return is_aws(basename(w)).then(|| &rest[i + 1..]),
        }
    }
    None
}

/// `ssm … start-session`, `ecs … execute-command` or `ecs … run-task`.
fn aws_operation(args: &[&str]) -> Option<TunnelKind> {
    let after = |service: &str| {
        args.iter()
            .position(|w| *w == service)
            .map(|i| &args[i + 1..])
            .unwrap_or_default()
    };
    if after("ssm").contains(&"start-session") {
        return Some(TunnelKind::SsmStartSession);
    }
    let ecs = after("ecs");
    if ecs.contains(&"execute-command") {
        return Some(TunnelKind::EcsExecuteCommand);
    }
    if ecs.contains(&"run-task") {
        return Some(TunnelKind::EcsRunTask);
    }
    None
}

/// The cheap first pass: could [`match_tunnel`] match a process whose
/// executable's short name is `comm`? Only these processes have their argv
/// read. `session-manage…` covers the kernel's truncation of
/// `session-manager-plugin` (15 bytes on Linux, 16 in macOS `p_comm`);
/// `python*` is case-insensitive (macOS framework Python is `Python`).
pub fn is_candidate(comm: &str) -> bool {
    let comm = comm.to_ascii_lowercase();
    comm.starts_with("session-manage") || is_aws(&comm) || comm.starts_with("python")
}

// ── what it depends on ───────────────────────────────────────────────────────

/// The process table, read once per poll; `None` when it could not be read.
pub type SnapshotSource = Arc<dyn Fn() -> Option<Vec<ProcessRow>> + Send + Sync>;
/// The value of [`AGENT_SESSION_ENV`] in `pid`'s environment, if readable.
pub type EnvMarkerReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;
/// `pid`'s group, executable and start time now (`None`: gone or unreadable).
pub type IdentityReader = Arc<dyn Fn(u32) -> Option<ProcIdentity> + Send + Sync>;
/// The pids (each its own group) the broker has ledgered now.
pub type LedgerSource = Arc<dyn Fn() -> Vec<u32> + Send + Sync>;
/// The policy's `watcher` mode, `None` when no valid policy is loaded.
pub type ModeSource = Arc<dyn Fn() -> Option<WatcherMode> + Send + Sync>;
/// Sends a frame to the operator connections that declared `env_tunnel_confirm`.
pub type Notify = Arc<dyn Fn(ServerMsg) + Send + Sync>;
/// Now (monotonic), for the notice window.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The live agent sessions, as the session manager knows them.
pub trait AgentSessions: Send + Sync {
    /// The focus tag of the session whose `claude` has this pid.
    fn tag_of_pid(&self, pid: u32) -> Option<String>;
    /// Is a session with this tag running now?
    fn is_live_tag(&self, tag: &str) -> bool;
}

/// SIGKILL, real by default, a recorder in tests. `Ok` only when the signal
/// was delivered.
pub trait Killer: Send + Sync {
    fn kill_group(&self, pgid: u32) -> Result<(), KillError>;
    fn kill_pid(&self, pid: u32) -> Result<(), KillError>;
}

/// Real signals through [`crate::ipc::orphans::Target`], which never signals
/// pid 0 or 1 or the daemon's own process group.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemKiller;

impl Killer for SystemKiller {
    fn kill_group(&self, pgid: u32) -> Result<(), KillError> {
        crate::ipc::orphans::Target::Group(pgid)
            .try_signal(libc::SIGKILL)
            .map_err(|e| KillError::from_io(&e))
    }

    fn kill_pid(&self, pid: u32) -> Result<(), KillError> {
        crate::ipc::orphans::Target::Pid(pid)
            .try_signal(libc::SIGKILL)
            .map_err(|e| KillError::from_io(&e))
    }
}

/// Everything the watcher depends on.
pub struct WatcherConfig {
    pub snapshot: SnapshotSource,
    pub env_marker: EnvMarkerReader,
    pub identity: IdentityReader,
    pub ledger: LedgerSource,
    pub mode: ModeSource,
    pub sessions: Arc<dyn AgentSessions>,
    pub killer: Arc<dyn Killer>,
    pub audit: Arc<dyn AuditSink>,
    pub notify: Notify,
    pub clock: Clock,
    /// The daemon's own pid: never acted on.
    pub own_pid: u32,
    /// The daemon's own process group: never signalled as a group.
    pub own_pgid: u32,
    pub interval: Duration,
}

impl WatcherConfig {
    /// The real snapshot, environment and identity readers, killer, clock and
    /// the daemon's own pid and group; the rest given.
    pub fn new(
        ledger: LedgerSource,
        mode: ModeSource,
        sessions: Arc<dyn AgentSessions>,
        audit: Arc<dyn AuditSink>,
        notify: Notify,
    ) -> Self {
        Self {
            snapshot: Arc::new(real_snapshot),
            env_marker: Arc::new(read_env_marker),
            identity: Arc::new(real_identity),
            ledger,
            mode,
            sessions,
            killer: Arc::new(SystemKiller),
            audit,
            notify,
            clock: Arc::new(Instant::now),
            own_pid: std::process::id(),
            // SAFETY: getpgrp(2) has no failure mode.
            own_pgid: unsafe { libc::getpgrp() } as u32,
            interval: POLL_INTERVAL,
        }
    }
}

// ── the watcher ──────────────────────────────────────────────────────────────

/// The daemon's tunnel watcher. One per daemon.
pub struct TunnelWatcher {
    cfg: WatcherConfig,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// `(pid, start)` of the processes already acted on, forgotten once they
    /// leave the table.
    acted: HashSet<(u32, u64)>,
    /// The notice window of each focus (`None`: the unattributed ones).
    notices: HashMap<Option<String>, Notices>,
    /// The status last logged.
    logged: Option<WatcherStatus>,
}

/// One focus's notices: when the last went out, and what was held back since.
struct Notices {
    sent_at: Instant,
    held: u32,
    latest: Option<(TunnelKind, WatcherAction)>,
}

impl TunnelWatcher {
    pub fn new(cfg: WatcherConfig) -> Self {
        Self {
            cfg,
            state: Mutex::new(State::default()),
        }
    }

    /// What the watcher does now, and why.
    pub fn status(&self) -> WatcherStatus {
        watcher_status((self.cfg.mode)())
    }

    /// Read one snapshot and act on every unsanctioned tunnel process not
    /// acted on before. A failed snapshot is logged and changes nothing; under
    /// `watcher = "none"` nothing is read.
    pub fn poll_once(&self) -> Vec<Outcome> {
        let status = self.status();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.logged != Some(status) {
            info!(
                mode = status.mode.as_str(),
                source = status.source.as_str(),
                "env access watcher: mode changed"
            );
            st.logged = Some(status);
        }
        self.flush_notices(&mut st);
        if status.mode == WatcherMode::Off {
            return Vec::new();
        }
        let enforce = status.mode == WatcherMode::Enforce;

        let Some(rows) = (self.cfg.snapshot)() else {
            warn!("env access watcher: could not read the process table; trying again");
            return Vec::new();
        };
        let by_pid: HashMap<u32, &ProcessRow> = rows.iter().map(|r| (r.pid, r)).collect();
        st.acted
            .retain(|(pid, start)| by_pid.get(pid).is_some_and(|r| r.start == *start));

        let mut ledger: Option<HashSet<u32>> = None;
        let mut outcomes = Vec::new();
        for row in &rows {
            if row.pid == self.cfg.own_pid || st.acted.contains(&(row.pid, row.start)) {
                continue;
            }
            let Some(kind) = match_tunnel(&row.args) else {
                continue;
            };
            let chain = ancestors(&by_pid, row);
            let ledger = ledger.get_or_insert_with(|| (self.cfg.ledger)().into_iter().collect());
            if ledger.contains(&row.pid) || chain.iter().any(|p| ledger.contains(p)) {
                continue;
            }
            let (attribution, focus_tag) = self.attribute(row.pid, &chain);
            // A member of a broker tunnel's group that its parent left behind
            // (the plugin after the CLI exited) is the broker's too, unless
            // something ties it to an agent session: any same-session process
            // can join that group with setpgid(2).
            if attribution == Attribution::None && ledger.contains(&row.pgid) {
                continue;
            }
            st.acted.insert((row.pid, row.start));
            let safe_group = !ledger.contains(&row.pgid) && self.group_is_safe(row.pgid, &rows);
            let outcome = self.act(row, kind, attribution, focus_tag, safe_group, enforce);
            self.notice(&mut st, &outcome);
            outcomes.push(outcome);
        }
        outcomes
    }

    /// Kill or only report one unsanctioned tunnel process (its whole group
    /// when `safe_group`, else the process alone), and audit what happened.
    fn act(
        &self,
        row: &ProcessRow,
        kind: TunnelKind,
        attribution: Attribution,
        focus_tag: Option<String>,
        safe_group: bool,
        enforce: bool,
    ) -> Outcome {
        // An agent process has no controlling terminal. One that has, and is
        // tied to a session only by the inherited marker, is a terminal the
        // operator opened (a tmux server an agent started, say): reported only.
        let operator_terminal = attribution == Attribution::EnvMarker && row.tty;
        let (action, error) = if focus_tag.is_some() && enforce && !operator_terminal {
            self.kill(row, safe_group)
        } else {
            (WatcherAction::Seen, None)
        };

        let (kind_s, attribution_s) = (kind.as_str().to_owned(), attribution.as_str().to_owned());
        let event = match (action, focus_tag.clone()) {
            (WatcherAction::Killed, Some(focus_tag)) => Event::EnvTunnelUnsanctionedKilled {
                kind: kind_s,
                focus_tag,
                attribution: attribution_s,
            },
            (WatcherAction::KillFailed, Some(focus_tag)) => {
                Event::EnvTunnelUnsanctionedKillFailed {
                    kind: kind_s,
                    focus_tag,
                    attribution: attribution_s,
                    error: error.unwrap_or(KillError::Other).as_str().to_owned(),
                }
            }
            (WatcherAction::Vanished, Some(focus_tag)) => Event::EnvTunnelUnsanctionedVanished {
                kind: kind_s,
                focus_tag,
                attribution: attribution_s,
            },
            (_, focus_tag) => Event::EnvTunnelUnsanctionedSeen {
                kind: kind_s,
                attribution: attribution_s,
                focus_tag,
            },
        };
        self.cfg.audit.record(Entry::new(event, Utc::now()));
        info!(
            kind = kind.as_str(),
            attribution = attribution.as_str(),
            action = action.as_str(),
            error = error.map_or("-", KillError::as_str),
            focus_tag = focus_tag.as_deref().unwrap_or("-"),
            "env access watcher: a tunnel the broker did not open"
        );
        Outcome {
            pid: row.pid,
            kind,
            attribution,
            focus_tag,
            action,
            error,
        }
    }

    /// SIGKILL `row`'s group (or `row` alone), but only if it is still the
    /// process the snapshot showed: same group, executable and start time.
    fn kill(&self, row: &ProcessRow, safe_group: bool) -> (WatcherAction, Option<KillError>) {
        if (self.cfg.identity)(row.pid).as_ref() != Some(&row.identity()) {
            return (WatcherAction::Vanished, None);
        }
        let sent = if safe_group {
            self.cfg.killer.kill_group(row.pgid)
        } else {
            self.cfg.killer.kill_pid(row.pid)
        };
        match sent {
            Ok(()) => (WatcherAction::Killed, None),
            Err(e) => (WatcherAction::KillFailed, Some(e)),
        }
    }

    /// Announce `outcome` now, or hold it back when its focus had a notice
    /// less than [`NOTICE_WINDOW`] ago.
    fn notice(&self, st: &mut State, outcome: &Outcome) {
        let now = (self.cfg.clock)();
        let latest = (outcome.kind, outcome.action);
        match st.notices.get_mut(&outcome.focus_tag) {
            Some(n) if now.saturating_duration_since(n.sent_at) < NOTICE_WINDOW => {
                n.held += 1;
                n.latest = Some(latest);
            }
            held => {
                let count = held.map_or(0, |n| n.held) + 1;
                self.send(latest, outcome.focus_tag.clone(), count);
                st.notices.insert(
                    outcome.focus_tag.clone(),
                    Notices {
                        sent_at: now,
                        held: 0,
                        latest: None,
                    },
                );
            }
        }
    }

    /// Send one notice for every focus whose window has passed with notices
    /// held back, and forget the windows that passed quietly.
    fn flush_notices(&self, st: &mut State) {
        let now = (self.cfg.clock)();
        let passed = |n: &Notices| now.saturating_duration_since(n.sent_at) >= NOTICE_WINDOW;
        for (focus_tag, n) in st.notices.iter_mut() {
            if let (true, Some(latest)) = (passed(n), n.latest) {
                self.send(latest, focus_tag.clone(), n.held);
                *n = Notices {
                    sent_at: now,
                    held: 0,
                    latest: None,
                };
            }
        }
        st.notices.retain(|_, n| !passed(n));
    }

    fn send(
        &self,
        (kind, action): (TunnelKind, WatcherAction),
        focus_tag: Option<String>,
        count: u32,
    ) {
        (self.cfg.notify)(ServerMsg::EnvTunnelUnsanctioned {
            kind,
            focus_tag,
            action,
            count,
        });
    }

    /// `ancestry` when an ancestor is a live agent session's `claude`; else
    /// `env_marker` when the process's environment names a live session; else
    /// `none`. The environment is read only when the ancestry says nothing.
    fn attribute(&self, pid: u32, chain: &[u32]) -> (Attribution, Option<String>) {
        let sessions = &self.cfg.sessions;
        if let Some(tag) = chain.iter().find_map(|p| sessions.tag_of_pid(*p)) {
            return (Attribution::Ancestry, Some(tag));
        }
        match (self.cfg.env_marker)(pid) {
            Some(tag) if !tag.is_empty() && sessions.is_live_tag(&tag) => {
                (Attribution::EnvMarker, Some(tag))
            }
            _ => (Attribution::None, None),
        }
    }

    /// May `pgid` be killed as a whole? Not pid 0 or 1, not the daemon's own
    /// group, and not a group that holds a live agent session's `claude`
    /// (killing it would end the session, not only the tunnel).
    fn group_is_safe(&self, pgid: u32, rows: &[ProcessRow]) -> bool {
        pgid > 1
            && pgid != self.cfg.own_pgid
            && !rows
                .iter()
                .any(|r| r.pgid == pgid && self.cfg.sessions.tag_of_pid(r.pid).is_some())
    }

    /// Poll every `interval` on a thread of its own until the handle is
    /// stopped (or dropped). Logs the mode it starts in.
    pub fn start(self: Arc<Self>) -> WatcherHandle {
        let status = self.status();
        info!(
            mode = status.mode.as_str(),
            source = status.source.as_str(),
            "env access watcher: started"
        );
        self.state.lock().unwrap_or_else(|e| e.into_inner()).logged = Some(status);
        let (stop, stopped) = mpsc::channel::<()>();
        let interval = self.cfg.interval;
        let thread = std::thread::Builder::new()
            .name("env-tunnel-watcher".into())
            .spawn(move || loop {
                self.poll_once();
                match stopped.recv_timeout(interval) {
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            })
            .map_err(|e| warn!("env access watcher: could not start its thread: {e}"))
            .ok();
        WatcherHandle {
            stop: Some(stop),
            thread,
        }
    }
}

/// The parents of `row`, nearest first, up to [`MAX_DEPTH`]; stops at pid 0
/// or 1, a pid the table lacks, or a loop.
fn ancestors(by_pid: &HashMap<u32, &ProcessRow>, row: &ProcessRow) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut parent = row.ppid;
    while parent > 1 && chain.len() < MAX_DEPTH && parent != row.pid && !chain.contains(&parent) {
        chain.push(parent);
        match by_pid.get(&parent) {
            Some(p) => parent = p.ppid,
            None => break,
        }
    }
    chain
}

/// The running watcher; [`WatcherHandle::stop`] ends it.
pub struct WatcherHandle {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl WatcherHandle {
    /// Stop polling and wait for the thread to end.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ── reading the process table ────────────────────────────────────────────────
//
// A `ps -axo …,args=` snapshot reads the argv of every process (on macOS one
// `KERN_PROCARGS2` per process, the bulk of its cost). The watcher reads the
// cheap facts of every process (pid, parent, group, executable name,
// terminal, start time: macOS `proc_pidinfo`, Linux `/proc/<pid>/stat`) and
// the argv only of the few whose executable name `is_candidate`.

/// The cheap facts of one process.
struct Brief {
    ppid: u32,
    pgid: u32,
    comm: String,
    tty: bool,
    start: u64,
}

/// One snapshot of the process table (`None`, logged, when it cannot be read).
pub fn real_snapshot() -> Option<Vec<ProcessRow>> {
    let Some(pids) = all_pids() else {
        warn!("env access watcher: could not list processes");
        return None;
    };
    Some(
        pids.into_iter()
            .filter_map(|pid| {
                let b = brief(pid)?;
                let args = if is_candidate(&b.comm) {
                    // Another user's argv is not readable: its name stands in.
                    argv(pid).unwrap_or_else(|| b.comm.clone())
                } else {
                    String::new()
                };
                Some(ProcessRow {
                    pid,
                    ppid: b.ppid,
                    pgid: b.pgid,
                    comm: b.comm,
                    tty: b.tty,
                    start: b.start,
                    args,
                })
            })
            .collect(),
    )
}

/// `pid`'s group, executable name and start time now, from the same source
/// as [`real_snapshot`].
pub fn real_identity(pid: u32) -> Option<ProcIdentity> {
    let b = brief(pid)?;
    Some(ProcIdentity {
        pgid: b.pgid,
        comm: b.comm,
        start: b.start,
    })
}

#[cfg(target_os = "macos")]
fn all_pids() -> Option<Vec<u32>> {
    macos::all_pids()
}

#[cfg(target_os = "macos")]
fn brief(pid: u32) -> Option<Brief> {
    macos::brief(pid)
}

#[cfg(target_os = "macos")]
fn argv(pid: u32) -> Option<String> {
    argv_in_procargs2(&macos::procargs2(pid)?)
}

#[cfg(target_os = "linux")]
fn all_pids() -> Option<Vec<u32>> {
    Some(
        std::fs::read_dir("/proc")
            .ok()?
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect(),
    )
}

#[cfg(target_os = "linux")]
fn brief(pid: u32) -> Option<Brief> {
    parse_proc_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

#[cfg(target_os = "linux")]
fn argv(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let words: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|w| !w.is_empty())
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// `/proc/<pid>/stat`: `pid (comm) state ppid pgrp session tty_nr … starttime`
/// (the 22nd field). `comm` may hold spaces and parentheses: it ends at the
/// last `)`.
#[cfg(target_os = "linux")]
fn parse_proc_stat(stat: &str) -> Option<Brief> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_owned();
    // Fields from the 3rd (state) on.
    let rest: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    let field = |n: usize| rest.get(n - 3).copied();
    Some(Brief {
        ppid: field(4)?.parse().ok()?,
        pgid: field(5)?.parse().ok()?,
        comm,
        tty: field(7)?.parse::<i64>().ok()? != 0,
        start: field(22)?.parse().ok()?,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn all_pids() -> Option<Vec<u32>> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn brief(_pid: u32) -> Option<Brief> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn argv(_pid: u32) -> Option<String> {
    None
}

// ── reading the environment ──────────────────────────────────────────────────

/// The value of [`AGENT_SESSION_ENV`] in `pid`'s environment: macOS
/// `KERN_PROCARGS2`, Linux `/proc/<pid>/environ`; only for processes of the
/// daemon's own uid. Nothing else of the environment is kept.
pub fn read_env_marker(pid: u32) -> Option<String> {
    if pid <= 1 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        marker_in_procargs2(&macos::procargs2(pid)?)
    }
    #[cfg(target_os = "linux")]
    {
        use std::io::Read as _;
        use std::os::unix::fs::MetadataExt as _;
        let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
        // SAFETY: getuid(2) has no failure mode.
        if std::fs::metadata(&dir).ok()?.uid() != unsafe { libc::getuid() } {
            return None;
        }
        let mut environ = Vec::new();
        std::fs::File::open(dir.join("environ"))
            .ok()?
            .take(MAX_ENVIRON_BYTES)
            .read_to_end(&mut environ)
            .ok()?;
        marker_in_environ(&environ)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// The most of a process's environment read on Linux.
#[cfg(target_os = "linux")]
const MAX_ENVIRON_BYTES: u64 = 1024 * 1024;

/// [`AGENT_SESSION_ENV`]'s value in a NUL-separated `KEY=value` block.
pub fn marker_in_environ(environ: &[u8]) -> Option<String> {
    marker_in_strings(environ.split(|&b| b == 0))
}

/// The value of the first `NOSTROMO_AGENT_SESSION=…` among `strings`.
fn marker_in_strings<'a>(mut strings: impl Iterator<Item = &'a [u8]>) -> Option<String> {
    let prefix = format!("{AGENT_SESSION_ENV}=");
    strings.find_map(|s| {
        s.strip_prefix(prefix.as_bytes())
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::to_owned)
    })
}

/// A macOS `KERN_PROCARGS2` buffer: a native `int` argc, the executable
/// path, NUL padding, argc argv strings, then the environment strings. The
/// argc and an iterator from the first argv string on.
fn procargs2_strings(buf: &[u8]) -> Option<(usize, impl Iterator<Item = &[u8]>)> {
    const INT: usize = std::mem::size_of::<libc::c_int>();
    let argc = libc::c_int::from_ne_bytes(buf.get(..INT)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?;
    let rest = buf.get(INT..)?;
    // The executable path, then NUL padding up to the first argv string.
    let path_end = rest.iter().position(|&b| b == 0)?;
    let mut at = path_end;
    while rest.get(at) == Some(&0) {
        at += 1;
    }
    Some((argc, rest.get(at..)?.split(|&b| b == 0)))
}

/// [`AGENT_SESSION_ENV`]'s value in a macOS `KERN_PROCARGS2` buffer (only
/// the environment strings count, never an argument).
pub fn marker_in_procargs2(buf: &[u8]) -> Option<String> {
    let (argc, mut strings) = procargs2_strings(buf)?;
    for _ in 0..argc {
        strings.next()?;
    }
    // The environment ends at the first empty string.
    marker_in_strings(strings.take_while(|s| !s.is_empty()))
}

/// The argv in a macOS `KERN_PROCARGS2` buffer, joined by spaces (`None`
/// when the buffer holds fewer strings than its argc, or none).
pub fn argv_in_procargs2(buf: &[u8]) -> Option<String> {
    let (argc, strings) = procargs2_strings(buf)?;
    let words: Vec<String> = strings
        .take(argc)
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect();
    (argc > 0 && words.len() == argc).then(|| words.join(" "))
}

#[cfg(target_os = "macos")]
mod macos {
    /// `pid`'s `KERN_PROCARGS2` buffer, only when it runs as the daemon's uid.
    pub(super) fn procargs2(pid: u32) -> Option<Vec<u8>> {
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: getuid(2) has no failure mode.
        if uid_of(pid)? != unsafe { libc::getuid() } {
            return None;
        }
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size: libc::size_t = 0;
        // SAFETY: a size query: no buffer, `size` is valid for writes.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` is valid for writes of `size` bytes.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        buf.truncate(size);
        Some(buf)
    }

    /// The real uid `pid` runs as (`PROC_PIDTBSDINFO`).
    fn uid_of(pid: libc::c_int) -> Option<libc::uid_t> {
        bsdinfo(pid).map(|info| info.pbi_uid)
    }

    /// `pid`'s `proc_bsdinfo` (any user's process).
    fn bsdinfo(pid: libc::c_int) -> Option<libc::proc_bsdinfo> {
        // SAFETY: an all-zero proc_bsdinfo is a valid value (plain integers).
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is valid for writes of `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        (got == size).then_some(info)
    }

    /// `NODEV`: `e_tdev` of a process with no controlling terminal.
    const NODEV: u32 = u32::MAX;

    /// Every pid now (`proc_listallpids`).
    pub(super) fn all_pids() -> Option<Vec<u32>> {
        // SAFETY: a size query: no buffer.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let n = usize::try_from(n).ok()?;
        // Room for processes started since the query.
        let mut pids: Vec<libc::c_int> = vec![0; n + 64];
        let bytes = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::c_int>()).ok()?;
        // SAFETY: `pids` is valid for writes of `bytes` bytes.
        let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let got = usize::try_from(got).ok()?.min(pids.len());
        pids.truncate(got);
        Some(
            pids.into_iter()
                .filter_map(|p| u32::try_from(p).ok())
                .collect(),
        )
    }

    /// The cheap facts of `pid`: one `proc_pidinfo` call.
    pub(super) fn brief(pid: u32) -> Option<super::Brief> {
        let info = bsdinfo(libc::c_int::try_from(pid).ok()?)?;
        // `pbi_name` holds up to 32 bytes of the executable's name,
        // `pbi_comm` 16; either may be empty.
        let name = c_name(&info.pbi_name);
        let comm = if name.is_empty() {
            c_name(&info.pbi_comm)
        } else {
            name
        };
        Some(super::Brief {
            ppid: info.pbi_ppid,
            pgid: info.pbi_pgid,
            comm,
            tty: info.e_tdev != NODEV,
            start: info
                .pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
        })
    }

    /// A NUL-terminated (or full) C char array as a string.
    fn c_name(chars: &[libc::c_char]) -> String {
        let bytes: Vec<u8> = chars
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_proc_stat_line_gives_parent_group_terminal_and_start_even_with_odd_names() {
        let line = "4242 (my (odd) name) S 7 4240 4240 34816 4240 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 1000 10";
        let b = parse_proc_stat(line).expect("parses");
        assert_eq!(
            (b.ppid, b.pgid, b.comm.as_str(), b.tty, b.start),
            (7, 4240, "my (odd) name", true, 987654)
        );
        let detached =
            "9 (session-manager) S 1 9 9 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 55 1000 10";
        let b = parse_proc_stat(detached).expect("parses");
        assert!(!b.tty, "tty_nr 0 is no controlling terminal");
        assert!(parse_proc_stat("9 (truncated").is_none());
        assert!(parse_proc_stat("9 (x) S 1").is_none());
    }

    fn procargs2(argc: i32, strings: &[&str]) -> Vec<u8> {
        let mut buf = argc.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/usr/local/bin/aws\0\0\0\0");
        for s in strings {
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        buf
    }

    #[test]
    fn argv_comes_from_a_procargs2_buffer_and_stops_before_the_environment() {
        let buf = procargs2(
            4,
            &["aws", "ssm", "start-session", "--target", "HOME=/x", "", ""],
        );
        assert_eq!(
            argv_in_procargs2(&buf).as_deref(),
            Some("aws ssm start-session --target")
        );
    }

    #[test]
    fn a_procargs2_buffer_short_of_its_argc_or_without_arguments_has_no_argv() {
        assert_eq!(argv_in_procargs2(&procargs2(5, &["aws", "ssm"])), None);
        assert_eq!(argv_in_procargs2(&procargs2(0, &["HOME=/x"])), None);
        assert_eq!(argv_in_procargs2(&[1, 0]), None);
    }
}
