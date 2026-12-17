//! The tunnel watcher (G2w): the daemon kills SSM/ECS sessions an agent
//! started outside the broker.
//!
//! The production-shell guard reads the text of each tool call, so a sourced
//! shell function whose body runs `aws ssm start-session` opens a tunnel it
//! never sees. The watcher closes that by behaviour. Every
//! [`POLL_INTERVAL`] it reads one process snapshot and, for each process that
//! [`match_tunnel`] recognises:
//!
//! 1. **sanctioned** (left alone) when it or an ancestor is a child in the
//!    broker's live ledger, or it is in such a child's process group and
//!    nothing ties it to an agent session (step 2);
//! 2. else **attributed**: `ancestry` when an ancestor is a live agent
//!    session's `claude`; else `env_marker` when its environment carries
//!    [`AGENT_SESSION_ENV`] equal to a live session's tag; else `none`;
//! 3. **acted on**: attributed and the policy's `watcher` is `enforce` (or
//!    there is no policy): SIGKILL its process group (only the process when
//!    the group is the daemon's own, pid 0 or 1, a broker tunnel's, or holds
//!    a live agent session's `claude`), audited `env_tunnel_unsanctioned_killed`;
//!    attributed under `observe`, or `none` (the operator's own terminal):
//!    audited `env_tunnel_unsanctioned_seen`, never killed. Either way one
//!    [`ServerMsg::EnvTunnelUnsanctioned`] goes to the operator connections
//!    that declared `env_tunnel_confirm`.
//!
//! Each pid is acted on once (forgotten when it leaves the table, so a reused
//! pid is judged afresh). The audit and the daemon log hold closed facts only:
//! the kind, the attribution, the action and the focus tag; never a pid, an
//! argv, a path or a host. Of a process's environment only
//! [`AGENT_SESSION_ENV`] is read, and nothing else of it is kept.
//!
//! See `docs/environment-access.md` ("The tunnel watcher").

use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::broker::AuditSink;
use super::policy::WatcherMode;
use crate::approvals::audit::{Entry, Event};
use crate::approvals::guard::process_snapshot_grouped;
use crate::ipc::protocol::ServerMsg;

/// How often the process table is read.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The variable every agent session's `claude` is spawned with: its focus tag.
pub const AGENT_SESSION_ENV: &str = "NOSTROMO_AGENT_SESSION";

/// How many parents are walked for ancestry and sanction (a loop guard; real
/// trees are far shallower).
pub const MAX_DEPTH: usize = 64;

// ── what is seen ─────────────────────────────────────────────────────────────

/// One process: `ps -axo pid=,ppid=,pgid=,args=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    /// argv joined by spaces, as `ps` prints it.
    pub args: String,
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
    Killed,
    Seen,
}

impl WatcherAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Seen => "seen",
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

// ── what it depends on ───────────────────────────────────────────────────────

/// The process table, read once per poll; `None` when `ps` failed.
pub type SnapshotSource = Arc<dyn Fn() -> Option<Vec<ProcessRow>> + Send + Sync>;
/// The value of [`AGENT_SESSION_ENV`] in `pid`'s environment, if readable.
pub type EnvMarkerReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;
/// The pids (each its own group) the broker has ledgered now.
pub type LedgerSource = Arc<dyn Fn() -> Vec<u32> + Send + Sync>;
/// The policy's `watcher` mode, `None` when no policy is loaded.
pub type ModeSource = Arc<dyn Fn() -> Option<WatcherMode> + Send + Sync>;
/// Sends a frame to the operator connections that declared `env_tunnel_confirm`.
pub type Notify = Arc<dyn Fn(ServerMsg) + Send + Sync>;

/// The live agent sessions, as the session manager knows them.
pub trait AgentSessions: Send + Sync {
    /// The focus tag of the session whose `claude` has this pid.
    fn tag_of_pid(&self, pid: u32) -> Option<String>;
    /// Is a session with this tag running now?
    fn is_live_tag(&self, tag: &str) -> bool;
}

/// SIGKILL, real by default, a recorder in tests.
pub trait Killer: Send + Sync {
    fn kill_group(&self, pgid: u32);
    fn kill_pid(&self, pid: u32);
}

/// Real signals through [`crate::ipc::orphans::Target`], which never signals
/// pid 0 or 1 or the daemon's own process group.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemKiller;

impl Killer for SystemKiller {
    fn kill_group(&self, pgid: u32) {
        crate::ipc::orphans::Target::Group(pgid).signal(libc::SIGKILL);
    }

    fn kill_pid(&self, pid: u32) {
        crate::ipc::orphans::Target::Pid(pid).signal(libc::SIGKILL);
    }
}

/// Everything the watcher depends on.
pub struct WatcherConfig {
    pub snapshot: SnapshotSource,
    pub env_marker: EnvMarkerReader,
    pub ledger: LedgerSource,
    pub mode: ModeSource,
    pub sessions: Arc<dyn AgentSessions>,
    pub killer: Arc<dyn Killer>,
    pub audit: Arc<dyn AuditSink>,
    pub notify: Notify,
    /// The daemon's own pid: never acted on.
    pub own_pid: u32,
    /// The daemon's own process group: never signalled as a group.
    pub own_pgid: u32,
    pub interval: Duration,
}

impl WatcherConfig {
    /// The real snapshot, environment reader, killer and the daemon's own
    /// pid and group; the rest given.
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
            ledger,
            mode,
            sessions,
            killer: Arc::new(SystemKiller),
            audit,
            notify,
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
    /// Pids already acted on, forgotten once they leave the table.
    acted: Mutex<HashSet<u32>>,
}

impl TunnelWatcher {
    pub fn new(cfg: WatcherConfig) -> Self {
        Self {
            cfg,
            acted: Mutex::new(HashSet::new()),
        }
    }

    /// Read one snapshot and act on every unsanctioned tunnel process not
    /// acted on before. A failed snapshot is logged and changes nothing.
    pub fn poll_once(&self) -> Vec<Outcome> {
        let Some(rows) = (self.cfg.snapshot)() else {
            warn!("env access watcher: could not read the process table; trying again");
            return Vec::new();
        };
        let by_pid: HashMap<u32, &ProcessRow> = rows.iter().map(|r| (r.pid, r)).collect();
        let mut acted = self.acted.lock().unwrap_or_else(|e| e.into_inner());
        acted.retain(|pid| by_pid.contains_key(pid));

        let mut ledger: Option<HashSet<u32>> = None;
        let mut outcomes = Vec::new();
        for row in &rows {
            if row.pid == self.cfg.own_pid || acted.contains(&row.pid) {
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
            acted.insert(row.pid);
            let safe_group = !ledger.contains(&row.pgid) && self.group_is_safe(row.pgid, &rows);
            outcomes.push(self.act(row, kind, attribution, focus_tag, safe_group));
        }
        outcomes
    }

    /// Kill or only report one unsanctioned tunnel process: its whole group
    /// when `safe_group`, else the process alone.
    fn act(
        &self,
        row: &ProcessRow,
        kind: TunnelKind,
        attribution: Attribution,
        focus_tag: Option<String>,
        safe_group: bool,
    ) -> Outcome {
        let enforce = (self.cfg.mode)().unwrap_or_default() == WatcherMode::Enforce;
        let action = match &focus_tag {
            Some(_) if enforce => {
                if safe_group {
                    self.cfg.killer.kill_group(row.pgid);
                } else {
                    self.cfg.killer.kill_pid(row.pid);
                }
                WatcherAction::Killed
            }
            _ => WatcherAction::Seen,
        };

        let event = match (action, &focus_tag) {
            (WatcherAction::Killed, Some(tag)) => Event::EnvTunnelUnsanctionedKilled {
                kind: kind.as_str().to_owned(),
                focus_tag: tag.clone(),
                attribution: attribution.as_str().to_owned(),
            },
            _ => Event::EnvTunnelUnsanctionedSeen {
                kind: kind.as_str().to_owned(),
                attribution: attribution.as_str().to_owned(),
                focus_tag: focus_tag.clone(),
            },
        };
        self.cfg.audit.record(Entry::new(event, Utc::now()));
        (self.cfg.notify)(ServerMsg::EnvTunnelUnsanctioned {
            kind,
            focus_tag: focus_tag.clone(),
            action,
        });
        info!(
            kind = kind.as_str(),
            attribution = attribution.as_str(),
            action = action.as_str(),
            focus_tag = focus_tag.as_deref().unwrap_or("-"),
            "env access watcher: a tunnel the broker did not open"
        );
        Outcome {
            pid: row.pid,
            kind,
            attribution,
            focus_tag,
            action,
        }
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
    /// stopped (or dropped).
    pub fn start(self: Arc<Self>) -> WatcherHandle {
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

/// One real `ps` snapshot as rows (logged and `None` when it fails).
pub fn real_snapshot() -> Option<Vec<ProcessRow>> {
    match process_snapshot_grouped() {
        Ok(rows) => Some(
            rows.into_iter()
                .map(|(pid, ppid, pgid, args)| ProcessRow {
                    pid,
                    ppid,
                    pgid,
                    args,
                })
                .collect(),
        ),
        Err(e) => {
            warn!("env access watcher: ps failed: {e}");
            None
        }
    }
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

/// [`AGENT_SESSION_ENV`]'s value in a macOS `KERN_PROCARGS2` buffer: a native
/// `int` argc, the executable path, NUL padding, argc argv strings, then the
/// environment strings.
pub fn marker_in_procargs2(buf: &[u8]) -> Option<String> {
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
    let mut strings = rest.get(at..)?.split(|&b| b == 0);
    for _ in 0..argc {
        strings.next()?;
    }
    // The environment ends at the first empty string.
    marker_in_strings(strings.take_while(|s| !s.is_empty()))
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
        (got == size).then_some(info.pbi_uid)
    }
}
