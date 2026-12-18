//! Children of the daemon that must not outlive it: a ledger of every CLI the
//! daemon spawns, the graceful stop used at shutdown, and the sweep that reaps
//! what a daemon that died without cleaning up left behind.
//!
//! The ledger is a small JSON file in the daemon's state dir (atomic write,
//! mode 0600). It holds, per CLI: pid, process-group id, start time, a
//! boot-unique marker and the program path. A clean exit removes it; a crash,
//! or a shutdown cut short, leaves it for the next start to [`sweep`].
//!
//! The sweep never kills on a pid alone. An entry is acted on only when the
//! pid is alive, still leads the recorded group, started when the record says
//! it did (within [`START_TIME_TOLERANCE_SECS`]) and its command line still
//! names the recorded program. Anything else is dropped without a signal.
//! Command text is never logged, only pids and group ids.
//!
//! Every record also carries the **boot id** of the machine boot it was written
//! in (see [`boot_id`]). The sweep acts on a record only when that id equals the
//! current boot's: a record from another boot, one with no id (an older daemon
//! wrote it) or an unreadable current id is dropped without a signal. A second,
//! independent check on the wall clock ([`BOOT_TOLERANCE_SECS`]) also refuses
//! what looks older than the boot; neither check can turn a refusal into a signal.
//!
//! Run Command's shells are ledgered too, in their own file ([`run_ledger_path_beside`])
//! so the CLIs' clean-exit `clear` never touches them. A run's record names
//! the group it leads and when it started, and says it is a run
//! ([`ChildRecord::run`]); it carries no command, argument, directory or output.
//! The sweep ends a leftover run's group with SIGHUP, then SIGKILL after the
//! grace (what Run Command's own shutdown does). See [`verified_run`] for how a
//! run's identity is established, also when its leader is already gone.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

/// Whether every session's CLI leads its own process group, so a group signal
/// reaches the background servers and subagents it started. One switch, so the
/// behaviour can be reverted by flipping it (the ledger and sweep follow it).
pub const SESSIONS_LEAD_OWN_GROUP: bool = true;

/// How long, in total and across all children, a SIGTERM gets before SIGKILL.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// How far a live process's start time may differ from the recorded one and
/// still count as the same process.
pub const START_TIME_TOLERANCE_SECS: u64 = 5;

/// How much earlier than the boot time a record's `started_at` may be before
/// the wall-clock check calls it stale. Only a second refusal next to the boot
/// id, so it can stay tight.
pub const BOOT_TOLERANCE_SECS: u64 = 1;

/// How long to wait for SIGKILLed children to be reaped.
pub const REAP_WAIT: Duration = Duration::from_millis(500);

const POLL: Duration = Duration::from_millis(20);
/// The longest a ledger write waits for the ledger lock. Writers hold the
/// session manager's `entries` mutex while they wait, so a wedged holder (a
/// stuck daemon on the other end of the lock) must cost one bounded pause, not
/// a stalled session manager; after it the write goes ahead without the lock.
pub const LEDGER_LOCK_WAIT: Duration = Duration::from_secs(1);
const LOCK_RETRY: Duration = Duration::from_millis(10);
const LEDGER_VERSION: u32 = 1;
/// Env var each CLI inherits, so a human can tell which daemon boot owns it.
pub const MARKER_ENV: &str = "NOSTROMO_DAEMON_BOOT";

// ── records ──────────────────────────────────────────────────────────────────

/// One CLI the daemon spawned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRecord {
    pub pid: u32,
    /// The process-group id (the pid itself when the child leads its group).
    pub pgid: u32,
    /// Whether the child was made leader of its own group at spawn.
    pub own_group: bool,
    /// Unix seconds when the child was spawned.
    pub started_at: u64,
    /// The daemon boot that spawned it.
    pub marker: String,
    /// The program that was executed (its command line must still contain it).
    /// Empty for a run: a run's shell may `exec` its command, so nothing about
    /// its command line is checked, or recorded.
    pub program: String,
    /// A Run Command shell, not a CLI: the sweep ends it with SIGHUP and
    /// verifies it by [`verified_run`].
    #[serde(default)]
    pub run: bool,
    /// The machine boot it was recorded in ([`boot_id`]). Absent in a record
    /// written by a daemon from before boot ids, and when the id could not be
    /// read: the sweep acts on neither.
    #[serde(default)]
    pub boot_id: Option<String>,
}

/// The file's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerFile {
    pub version: u32,
    /// The daemon that wrote it. A previous daemon that is still alive owns
    /// its children: the sweep leaves them alone.
    pub daemon_pid: u32,
    /// The boot marker of the daemon that wrote it, so a daemon can tell
    /// whether the file on disk is still its own (also when `children` is empty).
    #[serde(default)]
    pub marker: String,
    pub children: Vec<ChildRecord>,
}

/// Where the ledger sits beside a session id store.
pub fn ledger_path_beside(store_path: &Path) -> PathBuf {
    store_path.with_file_name("child-processes.json")
}

/// Where Run Command's ledger sits beside a session id store.
pub fn run_ledger_path_beside(store_path: &Path) -> PathBuf {
    store_path.with_file_name("run-processes.json")
}

/// The lock file that serialises ledger writers: a sibling of the ledger, never
/// renamed or removed, so the lock survives the ledger's own atomic replace.
pub fn lock_path_for(ledger: &Path) -> PathBuf {
    ledger.with_file_name("child-processes.lock")
}

/// A fresh boot-unique marker.
fn new_marker() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── the ledger ───────────────────────────────────────────────────────────────

/// The running daemon's record of the CLIs it has spawned.
pub struct ChildLedger {
    path: PathBuf,
    marker: String,
    /// The boot this daemon runs in, stored with every record.
    boot_id: Option<String>,
    entries: Mutex<Vec<ChildRecord>>,
    /// Whether this ledger has written the file: a ledger that never did has
    /// no claim on a file it finds there (another daemon's).
    wrote: AtomicBool,
}

impl ChildLedger {
    /// A ledger writing to `path`. Nothing is written until a child is
    /// recorded, so the previous daemon's file can still be swept first.
    pub fn new(path: PathBuf) -> Self {
        Self::with_boot_id(path, boot_id())
    }

    /// [`ChildLedger::new`] with the boot id given, so a test can say which boot
    /// the records are written in (or that it could not be read).
    pub fn with_boot_id(path: PathBuf, boot_id: Option<String>) -> Self {
        Self {
            path,
            marker: new_marker(),
            boot_id,
            entries: Mutex::new(Vec::new()),
            wrote: AtomicBool::new(false),
        }
    }

    /// This boot's marker.
    pub fn marker(&self) -> &str {
        &self.marker
    }

    /// Record a freshly spawned child.
    pub fn record(&self, pid: u32, own_group: bool, program: &Path) {
        let record = ChildRecord {
            pid,
            pgid: if own_group {
                pid
            } else {
                current_pgid_of(pid).unwrap_or(0)
            },
            own_group,
            started_at: unix_now(),
            marker: self.marker.clone(),
            program: program.to_string_lossy().into_owned(),
            run: false,
            boot_id: self.boot_id.clone(),
        };
        self.insert(record);
    }

    /// Record a freshly spawned Run Command shell, which leads its own group
    /// (`pid` is the group id). Nothing of the command is recorded.
    pub fn record_run(&self, pid: u32) {
        self.insert(ChildRecord {
            pid,
            pgid: pid,
            own_group: true,
            started_at: unix_now(),
            marker: self.marker.clone(),
            program: String::new(),
            run: true,
            boot_id: self.boot_id.clone(),
        });
    }

    fn insert(&self, record: ChildRecord) {
        let pid = record.pid;
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|r| r.pid != pid);
        entries.push(record);
        self.persist(&entries);
    }

    /// The pids of the children recorded now.
    pub fn pids(&self) -> Vec<u32> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.iter().map(|r| r.pid).collect()
    }

    /// Forget a child that has been stopped.
    pub fn forget(&self, pid: u32) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let before = entries.len();
        entries.retain(|r| r.pid != pid);
        if entries.len() != before {
            self.persist(&entries);
        }
    }

    /// The daemon is exiting cleanly with nothing left running: remove the file,
    /// but only if it is still this daemon's (its pid and boot marker). A newer
    /// daemon may have taken the file over while this one was shutting down; its
    /// record is not ours to delete.
    pub fn clear(&self) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.clear();
        if !self.wrote.swap(false, Ordering::SeqCst) {
            return;
        }
        let _lock = self.lock_file();
        if !self.file_is_ours() {
            info!("child ledger now belongs to another daemon boot: left in place");
            return;
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!("could not remove the child ledger: {e}"),
        }
    }

    /// Whether the file on disk carries this daemon's pid and boot marker. A
    /// missing file counts as ours (there is nothing of anyone else's to lose);
    /// an unreadable or foreign one does not.
    fn file_is_ours(&self) -> bool {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<LedgerFile>(&bytes)
                .map(|f| f.daemon_pid == std::process::id() && f.marker == self.marker)
                .unwrap_or(false),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// Hold an exclusive advisory lock on a sibling lock file for as long as the
    /// returned handle lives (it is released on drop, or when the process dies).
    /// Every ledger takes it around its check-and-write and check-and-remove,
    /// so another daemon's takeover cannot land between a ledger's "is this
    /// still mine?" check and its write or removal. Best effort: if the lock
    /// cannot be taken within [`LEDGER_LOCK_WAIT`] the caller carries on without
    /// it, as it did before.
    fn lock_file(&self) -> Option<std::fs::File> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(lock_path_for(&self.path))
            .map_err(|e| warn!("could not open the child ledger lock: {e}"))
            .ok()?;
        let deadline = std::time::Instant::now() + LEDGER_LOCK_WAIT;
        loop {
            // SAFETY: plain syscall on a descriptor this function owns.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Some(file);
            }
            let err = std::io::Error::last_os_error();
            let contended = err.raw_os_error() == Some(libc::EWOULDBLOCK);
            if !contended || std::time::Instant::now() >= deadline {
                warn!("could not lock the child ledger: {err}");
                return None;
            }
            std::thread::sleep(LOCK_RETRY);
        }
    }

    fn persist(&self, entries: &[ChildRecord]) {
        // Once this ledger has written the file, a later write must not clobber
        // a file that a newer daemon has since taken over (the overlap while an
        // old daemon is still shutting down). The first write ever is the
        // takeover itself: the startup sweep has already dealt with what was there.
        let _lock = self.lock_file();
        if self.wrote.load(Ordering::SeqCst) && !self.file_is_ours() {
            return;
        }
        self.wrote.store(true, Ordering::SeqCst);
        let file = LedgerFile {
            version: LEDGER_VERSION,
            daemon_pid: std::process::id(),
            marker: self.marker.clone(),
            children: entries.to_vec(),
        };
        if let Err(e) = write_ledger_file(&self.path, &file) {
            warn!("could not write the child ledger: {e}");
        }
    }
}

/// Write `file` to `path`: temp file in the same dir (0600), fsync, rename.
pub fn write_ledger_file(path: &Path, file: &LedgerFile) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec(file).map_err(std::io::Error::other)?;
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Read a ledger file. Missing, unreadable, corrupt or of another version: `None`.
pub fn read_ledger_file(path: &Path) -> Option<LedgerFile> {
    let bytes = std::fs::read(path).ok()?;
    let file: LedgerFile = serde_json::from_slice(&bytes).ok()?;
    (file.version == LEDGER_VERSION).then_some(file)
}

// ── signals ──────────────────────────────────────────────────────────────────

/// What a signal is aimed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A process group the daemon created (the group id is the leader's pid).
    Group(u32),
    /// A single process.
    Pid(u32),
}

impl Target {
    pub fn signal(self, sig: libc::c_int) {
        let _ = self.try_signal(sig);
    }

    /// [`Target::signal`], with its result. A target out of reach (pid 0 or
    /// 1, or this process's own group) is never signalled and is an
    /// [`std::io::ErrorKind::InvalidInput`] error with no OS error code.
    pub fn try_signal(self, sig: libc::c_int) -> std::io::Result<()> {
        // SAFETY: plain syscalls; a stale id fails with ESRCH. `valid_id`
        // keeps pid 0 / 1 and our own group out of reach of a group signal.
        let rc = unsafe {
            match self {
                Target::Group(g) if valid_group(g) => libc::killpg(g as libc::pid_t, sig),
                Target::Pid(p) if p > 1 => libc::kill(p as libc::pid_t, sig),
                _ => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "out of reach",
                    ))
                }
            }
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Whether anything is still there to signal. A zombie counts as there, so
    /// a child the daemon owns must be reaped (`try_wait`) before it is asked.
    pub fn exists(self) -> bool {
        // SAFETY: signal 0 only checks that the target can be signalled.
        let rc = unsafe {
            match self {
                Target::Group(g) if valid_group(g) => libc::killpg(g as libc::pid_t, 0),
                Target::Pid(p) if p > 1 => libc::kill(p as libc::pid_t, 0),
                _ => return false,
            }
        };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Is `pid` a child of this process that has not been reaped yet: still
/// running, or exited and waiting to be waited for? Unlike `Child::try_wait`
/// this never reaps (`waitid` with `WNOWAIT`), so asking does not turn a
/// zombie into a freed pid. `false` once it has been reaped (or was never ours).
pub fn child_unreaped(pid: u32) -> bool {
    // SAFETY: `waitid` fills a zeroed `siginfo_t` we own; `WNOWAIT | WNOHANG`
    // leaves the child's state untouched and never blocks.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
    }
}

/// A group id that is safe to hand to `killpg`: not 0/1 and not the daemon's own group.
fn valid_group(g: u32) -> bool {
    // SAFETY: getpgrp has no failure mode.
    g > 1 && g != unsafe { libc::getpgrp() } as u32
}

fn current_pgid_of(pid: u32) -> Option<u32> {
    // SAFETY: plain syscall.
    let g = unsafe { libc::getpgid(pid as libc::pid_t) };
    (g > 0).then_some(g as u32)
}

/// SIGTERM every target, wait up to `grace` in total for all of them to be
/// gone (as judged by `gone`, polled), then SIGKILL the ones still there.
/// `reap` is called on every poll so the caller can `try_wait` its children.
/// Returns the targets that needed SIGKILL.
pub fn terminate(targets: &[Target], grace: Duration, reap: impl FnMut()) -> Vec<Target> {
    let signalled: Vec<(Target, libc::c_int)> =
        targets.iter().map(|t| (*t, libc::SIGTERM)).collect();
    terminate_with(&signalled, grace, reap)
}

/// [`terminate`] with the first signal chosen per target (Run Command's
/// shells get SIGHUP, as at its own shutdown).
pub fn terminate_with(
    targets: &[(Target, libc::c_int)],
    grace: Duration,
    mut reap: impl FnMut(),
) -> Vec<Target> {
    let targets: Vec<Target> = targets
        .iter()
        .map(|(t, sig)| {
            t.signal(*sig);
            *t
        })
        .collect();
    let targets = targets.as_slice();
    let deadline = std::time::Instant::now() + grace;
    loop {
        reap();
        if targets.iter().all(|t| !t.exists()) || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL);
    }
    // Re-signals `Group(g)` stragglers after the grace, guarded only by `exists()`.
    // A group id is the leader's pid, and a group that still has a member keeps
    // that id from being reused, so a hit is a real straggler; a group that
    // emptied has `exists() == false` and is skipped. Not airtight, but
    // vanishingly unlikely to go wrong: the window is a group that empties
    // during the grace period and whose id is recycled into a new group leader
    // before this check runs.
    let stragglers: Vec<Target> = targets.iter().copied().filter(|t| t.exists()).collect();
    for t in &stragglers {
        t.signal(libc::SIGKILL);
    }
    let reap_deadline = std::time::Instant::now() + REAP_WAIT;
    while !stragglers.is_empty() && std::time::Instant::now() < reap_deadline {
        reap();
        if stragglers.iter().all(|t| !t.exists()) {
            break;
        }
        std::thread::sleep(POLL);
    }
    stragglers
}

// ── sweep ────────────────────────────────────────────────────────────────────

/// What a sweep did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepReport {
    /// Pids whose group (or process) was signalled.
    pub terminated: Vec<u32>,
    /// Entries that did not verify (gone, reused, mismatched): dropped, not signalled.
    pub dropped: usize,
    /// The record was left alone because the daemon that wrote it is alive.
    pub previous_daemon_alive: bool,
}

/// Reap what the previous daemon's CLIs left running. Call once at startup,
/// before this daemon records anything. The file is removed afterwards.
pub fn sweep(path: &Path, grace: Duration) -> SweepReport {
    sweep_with_boot(path, grace, Boot::current)
}

/// [`sweep`] with the source of the boot injectable, so a test can say what
/// boot it is, or that it cannot be read.
pub fn sweep_with_boot(path: &Path, grace: Duration, boot: impl FnOnce() -> Boot) -> SweepReport {
    let mut report = SweepReport::default();
    let Some(file) = read_ledger_file(path) else {
        // Missing is the normal case; a corrupt file is no use to anyone.
        let _ = std::fs::remove_file(path);
        return report;
    };
    if file.daemon_pid != std::process::id()
        && file.daemon_pid > 1
        && Target::Pid(file.daemon_pid).exists()
    {
        // The daemon that wrote it is still running (or still shutting down):
        // its children are its own business, and its record stays.
        info!(
            daemon_pid = file.daemon_pid,
            "orphan sweep skipped: the previous daemon is still alive"
        );
        report.previous_daemon_alive = true;
        return report;
    }

    let boot = if file.children.is_empty() {
        Boot::default()
    } else {
        boot()
    };
    let mut targets: Vec<(Target, libc::c_int)> = Vec::new();
    let mut seen = HashSet::new();
    for rec in &file.children {
        if !seen.insert(rec.pid) {
            continue;
        }
        if rec.run {
            match verified_run(rec, &boot) {
                RunVerdict::Kill(t) => {
                    info!(
                        pid = rec.pid,
                        pgid = rec.pgid,
                        "orphan sweep: ending a leftover run"
                    );
                    report.terminated.push(rec.pid);
                    targets.push((t, libc::SIGHUP));
                }
                RunVerdict::Gone => {
                    debug!(
                        pid = rec.pid,
                        "orphan sweep: a run's group is gone, dropped"
                    );
                    report.dropped += 1;
                }
                RunVerdict::Refused(why) => {
                    info!(
                        pid = rec.pid,
                        pgid = rec.pgid,
                        reason = why,
                        "orphan sweep: a run's record does not match its group, dropped without a signal"
                    );
                    report.dropped += 1;
                }
            }
            continue;
        }
        match verified_target(rec, &boot) {
            Some(t) => {
                info!(
                    pid = rec.pid,
                    pgid = rec.pgid,
                    "orphan sweep: stopping a leftover session process"
                );
                report.terminated.push(rec.pid);
                targets.push((t, libc::SIGTERM));
            }
            None => {
                info!(
                    pid = rec.pid,
                    reason =
                        boot_refusal(rec, &boot).unwrap_or("record does not match a live process"),
                    "orphan sweep: record does not match a live process, dropped"
                );
                report.dropped += 1;
            }
        }
    }
    if !targets.is_empty() {
        let killed = terminate_with(&targets, grace, || {});
        for t in killed {
            match t {
                Target::Group(g) => info!(pgid = g, "orphan sweep: SIGKILL after grace"),
                Target::Pid(p) => info!(pid = p, "orphan sweep: SIGKILL after grace"),
            }
        }
    }
    let _ = std::fs::remove_file(path);
    report
}

/// The target for `rec`, only if the live process is the one that was recorded.
fn verified_target(rec: &ChildRecord, boot: &Boot) -> Option<Target> {
    if rec.pid <= 1 || rec.pgid <= 1 || rec.program.trim().is_empty() {
        return None;
    }
    if boot_refusal(rec, boot).is_some() {
        return None;
    }
    let live_pgid = current_pgid_of(rec.pid)?;
    if live_pgid != rec.pgid || (rec.own_group && rec.pgid != rec.pid) {
        return None;
    }
    let info = process_info(rec.pid)?;
    if !same_start(rec.started_at, info.elapsed_secs)
        || !command_names_program(&info.command, &rec.program)
    {
        return None;
    }
    Some(if rec.own_group {
        Target::Group(rec.pgid)
    } else {
        Target::Pid(rec.pid)
    })
}

/// What the sweep concluded about a run's record.
#[derive(Debug, PartialEq, Eq)]
enum RunVerdict {
    /// The group is the run's: end it.
    Kill(Target),
    /// Nothing of the group is left.
    Gone,
    /// Something is there but it cannot be shown to be the run's: left alone.
    Refused(&'static str),
}

/// How a run's group is shown to be the recorded one. A run's shell leads its
/// own group, so the group id is the shell's pid.
///
/// * **Recorded in this boot**: a record from another boot names a pid the
///   kernel has since handed out again (after a crash, a power loss or a
///   forced restart the file survives, the processes do not). It is refused
///   before anything else is looked at, and so is every record when the boot
///   cannot be identified. See [`boot_refusal`].
/// * **Leader alive**: it must still lead that group and have started when the
///   record says (within [`START_TIME_TOLERANCE_SECS`]). A recycled pid fails
///   the start time. Its command line is not looked at: the shell may have
///   `exec`ed the command.
/// * **Leader gone, group still has members** (a quiet grandchild): the kernel
///   does not hand a pid out again while a group of that id exists, so the id
///   still names the run's group unless the run's group emptied, the pid
///   wrapped, and a new leader's group lost its leader too. To rule out old
///   groups, every member must be listed and none may have started before the
///   record (a run's members are its shell's descendants). When `ps` cannot
///   list them, or one predates the record, nothing is signalled.
/// * **Nothing there**: dropped.
fn verified_run(rec: &ChildRecord, boot: &Boot) -> RunVerdict {
    if rec.pid <= 1 || rec.pgid != rec.pid {
        return RunVerdict::Refused("malformed record");
    }
    if let Some(why) = boot_refusal(rec, boot) {
        return RunVerdict::Refused(why);
    }
    let leader_alive = Target::Pid(rec.pid).exists();
    if leader_alive {
        let Some(info) = process_info(rec.pid) else {
            return RunVerdict::Refused("leader unreadable");
        };
        if current_pgid_of(rec.pid) != Some(rec.pgid)
            || !same_start(rec.started_at, info.elapsed_secs)
        {
            return RunVerdict::Refused("pid recycled");
        }
        return RunVerdict::Kill(Target::Group(rec.pgid));
    }
    if !Target::Group(rec.pgid).exists() {
        return RunVerdict::Gone;
    }
    let Some(members) = group_member_elapsed(rec.pgid) else {
        return RunVerdict::Refused("group members unreadable");
    };
    if members.is_empty() {
        return RunVerdict::Refused("group members unreadable");
    }
    let now = unix_now();
    let predates = members
        .iter()
        .any(|e| now.saturating_sub(*e) + START_TIME_TOLERANCE_SECS < rec.started_at);
    if predates {
        return RunVerdict::Refused("group member older than the run");
    }
    RunVerdict::Kill(Target::Group(rec.pgid))
}

/// What identifies the current boot: an opaque id (compared for equality) and
/// when it began (a wall-clock cross-check). Either may be unreadable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Boot {
    pub id: Option<String>,
    pub time: Option<u64>,
}

impl Boot {
    /// This machine's current boot.
    pub fn current() -> Self {
        Self {
            id: boot_id(),
            time: boot_time(),
        }
    }
}

/// Why `rec` cannot be trusted in the current boot, or `None` when it can.
///
/// Two independent refusals, either one enough, neither able to undo the other:
/// the record's boot id must equal the current one (a missing id on either side
/// never matches), and its `started_at` must not precede the boot time by more
/// than [`BOOT_TOLERANCE_SECS`] (also refused when the boot time is unreadable).
fn boot_refusal(rec: &ChildRecord, boot: &Boot) -> Option<&'static str> {
    let Some(current) = boot.id.as_deref() else {
        return Some("boot id unknown");
    };
    let Some(recorded) = rec.boot_id.as_deref() else {
        return Some("no boot id recorded");
    };
    if recorded != current {
        return Some("recorded in another boot");
    }
    match boot.time {
        None => Some("boot time unknown"),
        Some(b) if rec.started_at + BOOT_TOLERANCE_SECS < b => Some("recorded before this boot"),
        Some(_) => None,
    }
}

/// An opaque identifier of the current boot, equal for the whole life of one
/// boot and different after every reboot. `None` when it cannot be read.
///
/// macOS: the sysctl `kern.bootsessionuuid` (a fresh UUID per boot; not in the
/// public headers but present since macOS 10.12), else the exact
/// `kern.boottime` (seconds and microseconds) when that sysctl is unavailable.
/// Linux: `/proc/sys/kernel/random/boot_id`.
pub fn boot_id() -> Option<String> {
    boot_id_impl()
}

#[cfg(target_os = "macos")]
fn boot_id_impl() -> Option<String> {
    let mut buf = [0u8; 64];
    let mut len = buf.len() as libc::size_t;
    // SAFETY: the sysctl fills at most `len` bytes of `buf` and updates `len`;
    // both outlive the call.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        if let Some(id) = clean_boot_id(&String::from_utf8_lossy(&buf[..len.min(buf.len())])) {
            return Some(id);
        }
    }
    kern_boottime().map(|tv| format!("boottime:{}.{:06}", tv.tv_sec, tv.tv_usec))
}

#[cfg(target_os = "linux")]
fn boot_id_impl() -> Option<String> {
    clean_boot_id(&std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn boot_id_impl() -> Option<String> {
    None
}

/// The id text without its terminator (a C string's NUL, a file's newline);
/// `None` when nothing is left.
fn clean_boot_id(raw: &str) -> Option<String> {
    let id = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!id.is_empty()).then(|| id.to_string())
}

/// When this machine booted, in Unix seconds. `None` when it cannot be read.
pub fn boot_time() -> Option<u64> {
    boot_time_impl()
}

#[cfg(target_os = "macos")]
fn kern_boottime() -> Option<libc::timeval> {
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut len = std::mem::size_of::<libc::timeval>() as libc::size_t;
    // SAFETY: `kern.boottime` fills a `timeval`; `len` is its size and both
    // outlive the call.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&raw mut tv).cast::<libc::c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && tv.tv_sec > 0).then_some(tv)
}

#[cfg(target_os = "macos")]
fn boot_time_impl() -> Option<u64> {
    kern_boottime().map(|tv| tv.tv_sec as u64)
}

#[cfg(target_os = "linux")]
fn boot_time_impl() -> Option<u64> {
    parse_btime(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn boot_time_impl() -> Option<u64> {
    None
}

/// The `btime` line of `/proc/stat`.
#[cfg(any(target_os = "linux", test))]
fn parse_btime(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|v| v.trim().parse().ok())
}

fn same_start(recorded: u64, elapsed: u64) -> bool {
    unix_now().saturating_sub(elapsed).abs_diff(recorded) <= START_TIME_TOLERANCE_SECS
}

/// Whether a process command line is the recorded program: it contains the
/// recorded path, or one of its first two words (the program, or an
/// interpreter and its script) has the same file name. The file name alone is
/// enough because a CLI may retitle itself (`claude`); the pid, group and
/// start-time checks are what pin the process down.
fn command_names_program(command: &str, program: &str) -> bool {
    if command.contains(program) {
        return true;
    }
    let Some(name) = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
    else {
        return false;
    };
    command
        .split_whitespace()
        .take(2)
        .any(|word| Path::new(word).file_name().and_then(|n| n.to_str()) == Some(name))
}

// ── process identity ─────────────────────────────────────────────────────────

struct ProcessInfo {
    elapsed_secs: u64,
    command: String,
}

/// Elapsed time and command line of `pid`, from `ps` (the same flags work on
/// macOS and Linux). `None` when it does not exist or `ps` cannot say.
fn process_info(pid: u32) -> Option<ProcessInfo> {
    let ps = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| Path::new(p).exists())?;
    let out = Command::new(ps)
        .args([
            "-ww",
            "-o",
            "etime=",
            "-o",
            "command=",
            "-p",
            &pid.to_string(),
        ])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_ps_line(&String::from_utf8_lossy(&out.stdout))
}

/// Elapsed seconds of every process in group `pgid`, from `ps`. `None` when
/// `ps` cannot say.
fn group_member_elapsed(pgid: u32) -> Option<Vec<u64>> {
    let ps = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| Path::new(p).exists())?;
    let out = Command::new(ps)
        .args(["-A", "-o", "pgid=", "-o", "etime="])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_group_elapsed(&String::from_utf8_lossy(&out.stdout), pgid)
}

/// The elapsed seconds of the members of `pgid` in a `pgid etime` listing.
/// `None` when a line's group id cannot be read, or a member's elapsed time
/// cannot: such a line might be the member that predates the run, so identity
/// is not established.
fn parse_group_elapsed(listing: &str, pgid: u32) -> Option<Vec<u64>> {
    let mut members = Vec::new();
    for line in listing.lines().filter(|l| !l.trim().is_empty()) {
        let mut words = line.split_whitespace();
        let g: u32 = words.next()?.parse().ok()?;
        if g == pgid {
            members.push(parse_etime(words.next()?)?);
        }
    }
    Some(members)
}

fn parse_ps_line(line: &str) -> Option<ProcessInfo> {
    let line = line.trim_start();
    let (etime, command) = line.split_once(char::is_whitespace)?;
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    Some(ProcessInfo {
        elapsed_secs: parse_etime(etime)?,
        command: command.to_owned(),
    })
}

/// `[[dd-]hh:]mm:ss`.
fn parse_etime(s: &str) -> Option<u64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let parts = rest
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let secs = match parts.as_slice() {
        [m, s] => m * 60 + s,
        [h, m, s] => h * 3600 + m * 60 + s,
        _ => return None,
    };
    Some(days * 86_400 + secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_boot_time_is_a_moment_in_the_past_after_2020() {
        // Runs on whichever host the suite runs on: the sysctl on macOS, /proc/stat on Linux.
        let boot = boot_time().expect("the host's boot time must be readable");
        assert!(boot > 1_577_836_800, "boot time {boot} is before 2020");
        assert!(boot <= unix_now(), "boot time {boot} is in the future");
    }

    #[test]
    fn the_real_boot_id_is_readable_and_stable_within_a_boot() {
        // Runs on whichever host the suite runs on: the sysctl on macOS, /proc on Linux.
        let id = boot_id().expect("the host's boot id must be readable");
        assert!(id.len() >= 8, "implausibly short boot id {id:?}");
        assert!(
            !id.contains('\0') && id.trim() == id,
            "boot id {id:?} keeps a terminator"
        );
        assert_eq!(boot_id().as_deref(), Some(id.as_str()));
    }

    #[test]
    fn a_boot_id_loses_its_terminator_and_an_empty_one_is_none() {
        assert_eq!(clean_boot_id("abc-123\n").as_deref(), Some("abc-123"));
        assert_eq!(clean_boot_id("E79F-84A1\0\0").as_deref(), Some("E79F-84A1"));
        assert_eq!(clean_boot_id("\0"), None);
        assert_eq!(clean_boot_id("  \n"), None);
    }

    fn rec_in(boot_id: Option<&str>, started_at: u64) -> ChildRecord {
        ChildRecord {
            pid: 4242,
            pgid: 4242,
            own_group: true,
            started_at,
            marker: "m".into(),
            program: String::new(),
            run: true,
            boot_id: boot_id.map(str::to_string),
        }
    }

    fn boot_of(id: Option<&str>, time: Option<u64>) -> Boot {
        Boot {
            id: id.map(str::to_string),
            time,
        }
    }

    #[test]
    fn the_boot_rule_needs_the_same_id_and_a_record_no_older_than_the_boot() {
        let boot = boot_of(Some("A"), Some(1_000));
        assert_eq!(boot_refusal(&rec_in(Some("A"), 1_000), &boot), None);
        assert_eq!(
            boot_refusal(&rec_in(Some("A"), 999), &boot),
            None,
            "1 s of tolerance"
        );
        assert_eq!(
            boot_refusal(&rec_in(Some("A"), 998), &boot),
            Some("recorded before this boot")
        );
        assert_eq!(
            boot_refusal(&rec_in(Some("B"), 2_000), &boot),
            Some("recorded in another boot")
        );
        assert_eq!(
            boot_refusal(&rec_in(None, 2_000), &boot),
            Some("no boot id recorded")
        );
        assert_eq!(
            boot_refusal(&rec_in(Some("A"), 2_000), &boot_of(None, Some(1_000))),
            Some("boot id unknown")
        );
        assert_eq!(
            boot_refusal(&rec_in(Some("A"), 2_000), &boot_of(Some("A"), None)),
            Some("boot time unknown")
        );
    }

    #[test]
    fn btime_is_read_from_the_proc_stat_line() {
        let stat = "cpu  1 2 3\nbtime 1700000000\nprocesses 5\n";
        assert_eq!(parse_btime(stat), Some(1_700_000_000));
        assert_eq!(parse_btime("cpu 1\n"), None);
        assert_eq!(parse_btime("btime soon\n"), None);
    }

    #[test]
    fn an_unparseable_member_line_means_the_group_is_not_established() {
        assert_eq!(
            parse_group_elapsed("  42 00:10\n  42 01:00\n 7 00:01\n", 42),
            Some(vec![10, 60])
        );
        // A member whose time cannot be read, or a line whose group cannot.
        assert_eq!(parse_group_elapsed("42 00:10\n42 ???\n", 42), None);
        assert_eq!(parse_group_elapsed("42 00:10\nx 00:05\n", 42), None);
        // Another group's bad time is not this group's problem.
        assert_eq!(parse_group_elapsed("42 00:10\n7 ???\n", 42), Some(vec![10]));
    }

    #[test]
    fn etime_formats() {
        assert_eq!(parse_etime("00:05"), Some(5));
        assert_eq!(parse_etime("12:34"), Some(754));
        assert_eq!(parse_etime("01:02:03"), Some(3723));
        assert_eq!(parse_etime("2-01:02:03"), Some(2 * 86_400 + 3723));
        assert_eq!(parse_etime("garbage"), None);
    }

    #[test]
    fn ps_line_splits_etime_from_command() {
        let info = parse_ps_line("   01:05 /bin/sh /tmp/a b\n").unwrap();
        assert_eq!(info.elapsed_secs, 65);
        assert_eq!(info.command, "/bin/sh /tmp/a b");
        assert!(parse_ps_line("").is_none());
    }

    #[test]
    fn command_matching_by_path_or_file_name() {
        assert!(command_names_program(
            "/usr/local/bin/claude -p --x",
            "/usr/local/bin/claude"
        ));
        assert!(command_names_program(
            "claude --resume",
            "/Users/me/.local/bin/claude"
        ));
        assert!(command_names_program(
            "node /opt/cli/claude --x",
            "/opt/cli/claude"
        ));
        assert!(!command_names_program(
            "vim claude-notes",
            "/Users/me/.local/bin/claude"
        ));
        assert!(!command_names_program(
            "/bin/sh -c claude",
            "/Users/me/.local/bin/claude"
        ));
        assert!(!command_names_program(
            "/bin/sh /tmp/other",
            "/bin/nonexistent-cli"
        ));
    }

    // ── ledger writers are serialised by an advisory lock ─────────────────────

    use std::os::fd::AsRawFd as _;
    use std::sync::{mpsc, Arc, Barrier};

    const SH: &str = "/bin/sh";

    /// Hold the exclusive lock a second ledger writer would have to wait for.
    fn hold_ledger_lock(ledger_path: &Path) -> std::fs::File {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path_for(ledger_path))
            .unwrap();
        // SAFETY: plain syscall on a descriptor this function owns.
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
        file
    }

    /// Run `op` on a ledger that has already recorded a child, on another thread, while
    /// something else holds the ledger lock. It must not get through until the lock is let go.
    fn assert_waits_for_the_lock(what: &str, op: impl FnOnce(&ChildLedger) + Send + 'static) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child-processes.json");
        let ledger = Arc::new(ChildLedger::new(path.clone()));
        ledger.record(4001, true, Path::new(SH));
        assert!(path.exists(), "setup: the ledger has been written");

        let held = hold_ledger_lock(&path);
        let (done_tx, done_rx) = mpsc::channel();
        let worker = {
            let ledger = Arc::clone(&ledger);
            std::thread::spawn(move || {
                op(&ledger);
                let _ = done_tx.send(());
            })
        };

        let early = done_rx.recv_timeout(Duration::from_millis(300));
        drop(held);
        assert!(
            early.is_err(),
            "{what} went ahead while another writer held the ledger lock"
        );
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{what} never finished after the lock was released"));
        worker.join().unwrap();
    }

    #[test]
    fn a_ledger_write_gives_up_on_a_wedged_lock_holder_after_a_bounded_wait() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child-processes.json");
        let ledger = ChildLedger::new(path.clone());
        let _wedged = hold_ledger_lock(&path); // never let go
        let started = std::time::Instant::now();
        ledger.record(4003, true, Path::new(SH));
        let took = started.elapsed();
        assert!(
            took >= LEDGER_LOCK_WAIT,
            "it waited for the lock first: {took:?}"
        );
        assert!(
            took < LEDGER_LOCK_WAIT + Duration::from_secs(5),
            "the wait is bounded: {took:?}"
        );
        let recorded = read_ledger_file(&path).expect("the write went ahead without the lock");
        assert!(recorded.children.iter().any(|c| c.pid == 4003));
    }

    #[test]
    fn clearing_the_ledger_waits_for_whoever_holds_the_ledger_lock() {
        assert_waits_for_the_lock("clear", |l| l.clear());
    }

    #[test]
    fn recording_a_child_waits_for_whoever_holds_the_ledger_lock() {
        assert_waits_for_the_lock("record", |l| l.record(4002, true, Path::new(SH)));
    }

    #[test]
    fn forgetting_a_child_waits_for_whoever_holds_the_ledger_lock() {
        assert_waits_for_the_lock("forget", |l| l.forget(4001));
    }

    #[test]
    fn a_newer_daemons_takeover_is_never_deleted_by_the_old_daemons_clean_exit() {
        // The old daemon is shutting down (clear) just as the new one starts up (record).
        // Whichever order they land in, the file left behind must be the new daemon's.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child-processes.json");
        for round in 0..500 {
            let old = Arc::new(ChildLedger::new(path.clone()));
            old.record(5001, true, Path::new(SH));
            let new = Arc::new(ChildLedger::new(path.clone()));
            let start = Arc::new(Barrier::new(2));

            let a = {
                let (old, start) = (Arc::clone(&old), Arc::clone(&start));
                std::thread::spawn(move || {
                    start.wait();
                    old.clear();
                })
            };
            let b = {
                let (new, start) = (Arc::clone(&new), Arc::clone(&start));
                std::thread::spawn(move || {
                    start.wait();
                    new.record(5002, true, Path::new(SH));
                })
            };
            a.join().unwrap();
            b.join().unwrap();

            let file = read_ledger_file(&path).unwrap_or_else(|| {
                panic!("round {round}: the new daemon's ledger was deleted or damaged")
            });
            assert_eq!(
                file.marker,
                new.marker(),
                "round {round}: the file is not the new daemon's"
            );
            assert!(
                file.children.iter().any(|c| c.pid == 5002),
                "round {round}: the new daemon's child is missing"
            );
        }
    }
}
