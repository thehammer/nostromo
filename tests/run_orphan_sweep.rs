//! Run Command's shells and the startup sweep: what a daemon that died left
//! running is ended by the next one, and nothing it cannot prove is its own is
//! ever touched.
//!
//! A run is recorded in its own ledger (`run-processes.json`) from its spawn
//! until its shell is reaped. The record names the group (the shell's pid) and
//! when it started, never the command. The sweep ends a leftover run's whole
//! group (SIGHUP, then SIGKILL after the grace) when the live group is shown to
//! be the recorded one:
//!
//! * the leader is alive: it still leads that group and started when the
//!   record says (within 5 s), so a recycled pid is never signalled;
//! * the leader is gone but the group still has members (a quiet grandchild):
//!   every member is listed and none predates the record;
//! * nothing of the group is left: the record is dropped, quietly.
//!
//! And only a record written in this very boot is acted on (same boot id, and not
//! older than the boot time): after an unclean reboot the file survives while pids
//! start over, so another boot's record names whatever holds that id now. With the
//! boot id unreadable, or recorded by an older daemon, nothing is.
//!
//! Every process signalled here is one the test started itself, and a guard
//! kills them by their group, and only while the group still exists, even when an
//! assertion fails first. Nothing here reads `~/.nostromo`. `quiet_runs_left_by_a_daemon_killed_with_sigkill...`
//! really kills a daemon front end (this test binary, run again as a child).
#![cfg(unix)]

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nostromo::ipc::orphans::{
    ledger_path_beside, read_ledger_file, run_ledger_path_beside, sweep, sweep_with_boot,
    write_ledger_file, Boot, ChildLedger, ChildRecord, LedgerFile, SweepReport,
};

#[path = "support/run_rig.rs"]
mod rig;
use rig::{Daemon, Peer, TAG};

const DEADLINE: Duration = Duration::from_secs(10);

// ── helpers ──────────────────────────────────────────────────────────────────

/// The boot id every record in these tests was written under, and the one the
/// sweep is told is current (unless a test says otherwise).
const TEST_BOOT_ID: &str = "test-boot-id";

/// The current boot, as the sweep is told in a test: the test id, begun at `time`.
fn boot_at(time: u64) -> Boot {
    Boot {
        id: Some(TEST_BOOT_ID.into()),
        time: Some(time),
    }
}

/// A boot long ago: these tests are about the group and the start time, not about
/// how long the host has been up (the boot checks have tests of their own).
fn test_boot() -> Boot {
    boot_at(1)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The process state letters (`S`, `R`, `Z`, ...), or `None` when there is no such process.
fn state_of(pid: u32) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Gone, or a zombie waiting to be reaped (which is as good as gone).
fn is_gone(pid: u32) -> bool {
    state_of(pid).is_none_or(|s| s.starts_with('Z'))
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn pid_in(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// A pid that has just stopped existing, and was never a group leader.
fn dead_pid() -> u32 {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "true"])
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// What a run's record says (what the daemon writes for a run it spawned as `pid`).
fn run_record(pid: u32) -> ChildRecord {
    ChildRecord {
        pid,
        pgid: pid,
        own_group: true,
        started_at: now(),
        marker: "test-boot".into(),
        program: String::new(),
        run: true,
        boot_id: Some(TEST_BOOT_ID.into()),
    }
}

fn write(path: &Path, daemon_pid: u32, children: Vec<ChildRecord>) {
    write_ledger_file(
        path,
        &LedgerFile {
            version: 1,
            daemon_pid,
            marker: "boot-test".into(),
            children,
        },
    )
    .unwrap();
}

fn run_ledger_in(dir: &Path) -> PathBuf {
    dir.join("run-processes.json")
}

// ── processes the test starts ────────────────────────────────────────────────

/// A process the test started in a group of its own. Killed on drop (by its exact
/// pid, and its exact group) if it is still around.
struct Started {
    child: Child,
    pid: u32,
    reaped: bool,
}

impl Started {
    /// `program args` leading a new group, stdio closed.
    fn own_group(program: &str, args: &[&str]) -> Self {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = cmd.spawn().expect("spawn");
        let pid = child.id();
        Self {
            child,
            pid,
            reaped: false,
        }
    }

    /// A quiet run: prints nothing, outlives anything that is not a signal.
    fn quiet_sleeper() -> Self {
        Self::own_group("sleep", &["600"])
    }

    /// `/bin/sh <script>` leading a new group, once the script says it is ready.
    fn script(dir: &Path, name: &str, template: &str) -> (Self, PathBuf, PathBuf) {
        let script = dir.join(format!("{name}.sh"));
        let ready = dir.join(format!("{name}.ready"));
        let bg_file = dir.join(format!("{name}.bg"));
        let text = template
            .replace("@READY@", ready.to_str().unwrap())
            .replace("@BG@", bg_file.to_str().unwrap());
        std::fs::write(&script, text).unwrap();
        let proc = Self::own_group("/bin/sh", &[script.to_str().unwrap()]);
        wait_until("the script to start", || ready.exists());
        (proc, script, bg_file)
    }

    /// Reap the child if it has exited. True once it has been reaped.
    fn try_reap(&mut self) -> bool {
        if !self.reaped && matches!(self.child.try_wait(), Ok(Some(_))) {
            self.reaped = true;
        }
        self.reaped
    }

    fn assert_untouched(&mut self, why: &str) {
        assert!(
            !self.try_reap() && !is_gone(self.pid),
            "{why}: pid {} must still be running",
            self.pid
        );
    }
}

/// SIGKILL the group `pgid`, but only while it still exists. A group id is never
/// handed out as a pid while the group has a member, so a group that exists is the one
/// the test made; one that is gone must not be signalled, because its id may by now be
/// a stranger's. Never `kill` a pid the test no longer holds.
fn end_group_if_present(pgid: u32) {
    if pgid <= 1 {
        return;
    }
    // SAFETY: signal 0 only probes; the kill follows only a group that exists.
    unsafe {
        if libc::killpg(pgid as libc::pid_t, 0) == 0 {
            libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if self.reaped {
            // The leader no longer pins its pid: only a group that still has members is ours.
            end_group_if_present(self.pid);
        } else {
            // The leader is unreaped (a zombie at worst), so its pid and group are still ours.
            // SAFETY: the group is the one this test created for this child.
            unsafe {
                libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A run whose leader is gone while a grandchild still sleeps in its group:
/// `sh` starts `sleep 600` in the background and exits; the test reaps it.
struct LeaderlessGroup {
    /// The (dead) leader's pid, which is also the group's id.
    pid: u32,
    sleeper: u32,
}

impl LeaderlessGroup {
    fn new(dir: &Path) -> Self {
        let bg_file = dir.join("leaderless.bg");
        let mut leader = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 600 &\necho $! > '{}'", bg_file.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn the leader");
        let pid = leader.id();
        leader.wait().expect("reap the leader");
        let Some(sleeper) = pid_in(&bg_file) else {
            // SAFETY: the group this test just created.
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            panic!("the leader did not write the sleeper's pid before exiting");
        };
        let group = Self { pid, sleeper };
        // SAFETY: signal 0 only probes.
        let leader_exists = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        assert!(!leader_exists, "setup: the leader must be truly gone");
        assert!(!is_gone(sleeper), "setup: the sleeper must be running");
        group
    }
}

impl Drop for LeaderlessGroup {
    fn drop(&mut self) {
        // The sleeper is in this group, so ending the group ends it; the sleeper's own
        // pid is never signalled (it may be reaped and recycled by now).
        end_group_if_present(self.pid);
    }
}

/// A CLI that starts a background `sleep` and waits on it.
const LEADER_WITH_BG: &str = "sleep 300 &\necho $! > @BG@\necho ready > @READY@\nwait\n";
/// A run's shell that ignores SIGTERM and interrupts (as does its child) but not hangups.
const IGNORES_TERM: &str =
    "trap '' TERM INT\nsleep 300 &\necho $! > @BG@\necho ready > @READY@\nwhile :; do wait; done\n";
/// A run's shell that ignores hangups too, as does its child: only SIGKILL ends it.
const IGNORES_EVERYTHING: &str = "trap '' HUP TERM INT\nsleep 300 &\necho $! > @BG@\necho ready > @READY@\nwhile :; do wait; done\n";

/// Run the sweep while reaping `procs` (they are children of this test; a real orphan is
/// reaped by init, and until then it would still look like a member of its group).
fn sweep_reaping(path: &Path, grace: Duration, procs: &mut [&mut Started]) -> SweepReport {
    sweep_reaping_in(path, grace, procs, test_boot)
}

/// [`sweep_reaping`] under the boot the caller names.
fn sweep_reaping_in(
    path: &Path,
    grace: Duration,
    procs: &mut [&mut Started],
    boot: fn() -> Boot,
) -> SweepReport {
    let p = path.to_path_buf();
    let handle = std::thread::spawn(move || sweep_with_boot(&p, grace, boot));
    while !handle.is_finished() {
        for pr in procs.iter_mut() {
            pr.try_reap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    handle.join().expect("the sweep must not panic")
}

// ── the log, as the sweep wrote it ───────────────────────────────────────────

static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[derive(Clone)]
struct LogSink;

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOG.lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = LogSink;
    fn make_writer(&'a self) -> LogSink {
        LogSink
    }
}

/// Record every event of this process, at every level, from every thread (the
/// sweep may run on another thread than the test). Once, and process-wide, so
/// parallel tests cannot disturb each other's capture.
fn capture_logs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_target(false)
            .with_writer(LogSink)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("no other global subscriber");
    });
}

fn log_text() -> String {
    String::from_utf8_lossy(&LOG.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
}

/// The log lines that name `pid` as a field (`pid=123`, not `pgid=123`).
fn log_lines_about(pid: u32) -> Vec<String> {
    let field = format!("pid={pid}");
    log_text()
        .lines()
        .filter(|l| l.split_whitespace().any(|w| w == field))
        .map(str::to_string)
        .collect()
}

fn loud(line: &str) -> bool {
    [" INFO ", " WARN ", " ERROR "]
        .iter()
        .any(|level| line.contains(level))
}

// ── a leftover run is ended, whole ───────────────────────────────────────────

#[test]
fn a_leftover_quiet_run_whose_shell_is_alive_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut run = Started::quiet_sleeper();
    write(&ledger, dead_pid(), vec![run_record(run.pid)]);

    let report = sweep_reaping(&ledger, Duration::from_secs(3), &mut [&mut run]);

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![run.pid],
            dropped: 0,
            previous_daemon_alive: false
        },
        "the verified leftover is the one thing ended"
    );
    wait_until("the run to be gone", || run.try_reap());
    assert!(!ledger.exists(), "a swept ledger is removed");
}

#[test]
fn a_leftover_run_is_ended_with_everything_it_left_in_its_group() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let (mut shell, _, bg_file) = Started::script(dir.path(), "run", LEADER_WITH_BG);
    let bg = pid_in(&bg_file).unwrap();
    write(&ledger, dead_pid(), vec![run_record(shell.pid)]);

    let report = sweep_reaping(&ledger, Duration::from_secs(3), &mut [&mut shell]);

    assert_eq!(report.terminated, vec![shell.pid]);
    wait_until("the shell to be gone", || shell.try_reap());
    wait_until("its background child to be gone", || is_gone(bg));
}

#[test]
fn a_leftover_run_that_ignores_sigterm_and_interrupts_ends_at_once_on_a_hangup_not_when_the_grace_runs_out(
) {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let (mut shell, _, bg_file) = Started::script(dir.path(), "run", IGNORES_TERM);
    let bg = pid_in(&bg_file).unwrap();
    write(&ledger, dead_pid(), vec![run_record(shell.pid)]);
    let grace = Duration::from_secs(8);

    let started = Instant::now();
    let report = sweep_reaping(&ledger, grace, &mut [&mut shell]);
    let took = started.elapsed();

    assert_eq!(report.terminated, vec![shell.pid]);
    assert!(
        took < grace / 2,
        "a run is sent a hangup first: it should be gone long before the {grace:?} grace, took {took:?}"
    );
    wait_until("the shell to be gone", || shell.try_reap());
    wait_until("its child to be gone", || is_gone(bg));
}

#[test]
fn a_leftover_run_that_ignores_hangups_is_killed_once_the_grace_runs_out_and_the_sweep_stays_bounded(
) {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let (mut shell, _, bg_file) = Started::script(dir.path(), "stubborn", IGNORES_EVERYTHING);
    let bg = pid_in(&bg_file).unwrap();
    write(&ledger, dead_pid(), vec![run_record(shell.pid)]);
    let grace = Duration::from_secs(1);

    let started = Instant::now();
    let report = sweep_reaping(&ledger, grace, &mut [&mut shell]);
    let took = started.elapsed();

    assert_eq!(report.terminated, vec![shell.pid]);
    assert!(
        took < grace + Duration::from_millis(2500),
        "the sweep took {took:?} with a {grace:?} grace"
    );
    wait_until("the shell to be gone", || shell.try_reap());
    wait_until("the hangup-ignoring child to be gone", || is_gone(bg));
}

#[test]
fn a_leftover_run_whose_shell_is_gone_but_whose_background_child_sleeps_on_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let group = LeaderlessGroup::new(dir.path());
    write(&ledger, dead_pid(), vec![run_record(group.pid)]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), test_boot);

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![group.pid],
            dropped: 0,
            previous_daemon_alive: false
        }
    );
    wait_until("the leaderless group's sleeper to be gone", || {
        is_gone(group.sleeper)
    });
    assert!(!ledger.exists());
}

// ── a record that does not match the live group is never acted on ────────────

#[test]
fn a_run_pid_that_a_stranger_now_holds_is_not_signalled_and_the_record_is_dropped_with_a_log_line_that_names_no_command(
) {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let canary = format!("CANARY{}", uuid::Uuid::new_v4().simple());
    let (mut stranger, script, _) = Started::script(dir.path(), &canary, LEADER_WITH_BG);
    // The record says the shell started an hour ago; the live process started just now.
    let mut record = run_record(stranger.pid);
    record.started_at = now() - 3600;
    write(&ledger, dead_pid(), vec![record]);

    let report = sweep_reaping(&ledger, Duration::from_secs(1), &mut [&mut stranger]);

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![],
            dropped: 1,
            previous_daemon_alive: false
        }
    );
    stranger.assert_untouched("a start time an hour off");
    assert!(!ledger.exists());
    let lines = log_lines_about(stranger.pid);
    assert!(
        lines
            .iter()
            .any(|l| l.contains(" INFO ") && l.contains("dropped without a signal")),
        "the refusal is logged at info with its pid; got {lines:?}"
    );
    let everything = log_text();
    assert!(
        !everything.contains(&canary) && !everything.contains(script.to_str().unwrap()),
        "the log names the stranger's command"
    );
}

#[test]
fn a_record_whose_group_is_not_its_own_pid_is_dropped_and_a_record_for_pid_one_never_signals_init()
{
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut other = Started::quiet_sleeper();
    let mut elsewhere = run_record(other.pid);
    elsewhere.pgid = other.pid + 1;
    let mut init = run_record(1);
    init.pgid = 1;
    let mut real = Started::quiet_sleeper();
    write(
        &ledger,
        dead_pid(),
        vec![elsewhere, init, run_record(real.pid)],
    );

    let report = sweep_reaping(
        &ledger,
        Duration::from_secs(3),
        &mut [&mut other, &mut real],
    );

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![real.pid],
            dropped: 2,
            previous_daemon_alive: false
        },
        "the two bogus records are dropped, and do not stop the real one from being ended"
    );
    other.assert_untouched("a record naming another group");
    wait_until("the real run to be gone", || real.try_reap());
}

#[test]
fn a_group_with_no_leader_but_a_member_older_than_the_record_is_not_signalled() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let group = LeaderlessGroup::new(dir.path());
    // A member that started before the record was written cannot be the run's.
    let mut record = run_record(group.pid);
    record.started_at = now() + 3600;
    write(&ledger, dead_pid(), vec![record]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), test_boot);

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![],
            dropped: 1,
            previous_daemon_alive: false
        }
    );
    assert!(
        !is_gone(group.sleeper),
        "the older group member must be left running"
    );
    assert!(!ledger.exists());
    let lines = log_lines_about(group.pid);
    assert!(
        lines
            .iter()
            .any(|l| l.contains(" INFO ") && l.contains("dropped without a signal")),
        "the refusal is logged at info; got {lines:?}"
    );
}

#[test]
fn a_record_for_a_group_that_no_longer_exists_is_dropped_quietly() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let gone = dead_pid();
    write(&ledger, dead_pid(), vec![run_record(gone)]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), test_boot);

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![],
            dropped: 1,
            previous_daemon_alive: false
        }
    );
    assert!(!ledger.exists());
    let loud_lines: Vec<String> = log_lines_about(gone)
        .into_iter()
        .filter(|l| loud(l))
        .collect();
    assert!(
        loud_lines.is_empty(),
        "an already-ended run is the normal case, not worth a log line above debug: {loud_lines:?}"
    );
}

// ── the CLI ledger and the run ledger live side by side ──────────────────────

#[test]
fn one_file_holding_a_cli_and_a_run_ends_both() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let (mut cli, script, bg_file) = Started::script(dir.path(), "cli", LEADER_WITH_BG);
    let bg = pid_in(&bg_file).unwrap();
    let mut run = Started::quiet_sleeper();
    let cli_record = ChildRecord {
        pid: cli.pid,
        pgid: cli.pid,
        own_group: true,
        started_at: now(),
        marker: "test-boot".into(),
        program: script.to_string_lossy().into_owned(),
        run: false,
        boot_id: Some(TEST_BOOT_ID.into()),
    };
    write(&ledger, dead_pid(), vec![cli_record, run_record(run.pid)]);

    let report = sweep_reaping(&ledger, Duration::from_secs(3), &mut [&mut cli, &mut run]);

    let mut ended = report.terminated.clone();
    ended.sort();
    let mut want = vec![cli.pid, run.pid];
    want.sort();
    assert_eq!(ended, want);
    assert_eq!(report.dropped, 0);
    wait_until("the CLI to be gone", || cli.try_reap());
    wait_until("its background child to be gone", || is_gone(bg));
    wait_until("the run to be gone", || run.try_reap());
    assert!(!ledger.exists());
}

#[test]
fn a_ledger_written_before_runs_were_recorded_still_reads_and_its_records_are_clis() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("child-processes.json");
    std::fs::write(
        &path,
        r#"{"version":1,"daemon_pid":4242,"marker":"m","children":[
            {"pid":10,"pgid":10,"own_group":true,"started_at":1700000000,
             "marker":"m","program":"/bin/sh"}]}"#,
    )
    .unwrap();

    let file = read_ledger_file(&path).expect("an older daemon's ledger is still readable");

    assert_eq!(file.children.len(), 1);
    assert!(!file.children[0].run, "no `run` field means a CLI");
    assert_eq!(file.children[0].program, "/bin/sh");
}

#[test]
fn the_run_ledger_is_a_file_of_its_own_that_a_clis_clean_exit_never_removes() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("sessions.json");
    let (cli_path, run_path) = (ledger_path_beside(&store), run_ledger_path_beside(&store));
    assert_ne!(cli_path, run_path);
    assert_eq!(cli_path.parent(), run_path.parent(), "side by side");

    let runs = ChildLedger::new(run_path.clone());
    let clis = ChildLedger::new(cli_path.clone());
    let run_pid = dead_pid();
    runs.record_run(run_pid);
    clis.record(dead_pid(), true, Path::new("/bin/sh"));
    clis.clear();

    assert!(!cli_path.exists(), "the CLI ledger's own clear removed it");
    let left = read_ledger_file(&run_path).expect("the run ledger is still there");
    assert_eq!(left.children.len(), 1);
    assert!(left.children[0].run);
    assert_eq!(left.children[0].pid, run_pid);
}

// ── a daemon that really dies ────────────────────────────────────────────────

const HELPER_DIR: &str = "RUN_ORPHAN_SWEEP_HELPER_DIR";
const HELPER_TEST: &str = "daemon_life_for_the_crash_test";

/// Not a test by itself: the "daemon" the crash test below kills. Started on its own
/// it does nothing. Launched by that test (with `HELPER_DIR` set), it is a real
/// daemon front end with Run Command's ledger on: it starts one quiet run through
/// the operator app's connection, says so, and waits to be killed.
#[tokio::test]
async fn daemon_life_for_the_crash_test() {
    let Ok(dir) = std::env::var(HELPER_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let daemon = Daemon::start(&[Peer::App]).await;
    daemon
        .terminals
        .lock()
        .unwrap()
        .set_run_ledger(Arc::new(ChildLedger::new(run_ledger_in(&dir))));
    let mut app = daemon.app().await;
    let script = format!(
        "sleep 600 &\necho $! > '{}'\nwait",
        dir.join("sleeper.pid").display()
    );
    let request = app.start(TAG, &script, None).await;
    app.started(&request).await;
    std::fs::write(dir.join("ready"), "").unwrap();
    // Killed by the test long before this; a bound so that it cannot outlive a test
    // that died.
    tokio::time::sleep(Duration::from_secs(120)).await;
}

/// The daemon stand-in and what it started; all of it is killed on drop, by exact pid.
struct Crash {
    daemon: Child,
    group: Option<u32>,
}

impl Drop for Crash {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        // The run's group, which holds its background child too, and only while it
        // exists: pids reported by the stand-in may be recycled once the run is gone.
        if let Some(g) = self.group {
            end_group_if_present(g);
        }
    }
}

#[test]
fn quiet_runs_left_by_a_daemon_killed_with_sigkill_are_ended_by_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = dir.path().to_path_buf();
    let helper_log = std::fs::File::create(scratch.join("helper.log")).unwrap();
    let daemon = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER_TEST, "--nocapture", "--test-threads=1"])
        .env(HELPER_DIR, &scratch)
        // Its temp dirs land inside ours, and go with it.
        .env("TMPDIR", &scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(helper_log)
        .spawn()
        .expect("start the daemon stand-in");
    let mut crash = Crash {
        daemon,
        group: None,
    };

    let ready = scratch.join("ready");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(ready.exists() && pid_in(&scratch.join("sleeper.pid")).is_some()) {
        let exited = crash.daemon.try_wait().ok().flatten();
        assert!(
            exited.is_none() && Instant::now() < deadline,
            "the daemon stand-in never got a run going (exited: {exited:?}); its log:\n{}",
            std::fs::read_to_string(scratch.join("helper.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Hand the guard what the run started before asserting anything, so a failing
    // assertion below still kills it: the sleeper by its pid, and the run's group by
    // the sleeper's group (the sleeper is in it).
    let sleeper = pid_in(&scratch.join("sleeper.pid")).unwrap();
    // SAFETY: plain syscall.
    let group = unsafe { libc::getpgid(sleeper as libc::pid_t) };
    crash.group = (group > 1).then_some(group as u32);

    // While the daemon lives, its run is in the ledger.
    let ledger = run_ledger_in(&scratch);
    let file = read_ledger_file(&ledger).expect("the daemon wrote the run ledger");
    assert_eq!(file.children.len(), 1, "{:?}", file.children);
    let rec = file.children[0].clone();
    assert!(rec.run);
    assert_eq!(rec.pid, rec.pgid);
    let shell = rec.pid;
    assert_eq!(file.daemon_pid, crash.daemon.id());
    assert!(!is_gone(shell) && !is_gone(sleeper));

    // The daemon dies without a chance to clean anything up.
    crash.daemon.kill().expect("SIGKILL the daemon stand-in");
    crash.daemon.wait().expect("reap it");

    assert!(
        !is_gone(shell) && !is_gone(sleeper),
        "a quiet run outlives its daemon: that is the leak"
    );
    let left = read_ledger_file(&ledger).expect("the ledger survived the crash");
    assert_eq!(left.children, vec![rec], "and so does the run's record");

    // The next daemon's start.
    let report = sweep(&ledger, Duration::from_secs(2));

    assert_eq!(
        report,
        SweepReport {
            terminated: vec![shell],
            dropped: 0,
            previous_daemon_alive: false
        }
    );
    wait_until("the run's shell to be gone", || is_gone(shell));
    wait_until("the run's background child to be gone", || is_gone(sleeper));
    assert!(!ledger.exists(), "a swept ledger is removed");
}

// ── only a record from this very boot is acted on ────────────────────────────

/// A CLI's record for `proc`, as the daemon wrote it just now.
fn cli_record(proc: &Started, script: &Path) -> ChildRecord {
    ChildRecord {
        pid: proc.pid,
        pgid: proc.pid,
        own_group: true,
        started_at: now(),
        marker: "test-boot".into(),
        program: script.to_string_lossy().into_owned(),
        run: false,
        boot_id: Some(TEST_BOOT_ID.into()),
    }
}

/// `record`, written in the boot with this id (or by a daemon that stored none).
fn recorded_in(mut record: ChildRecord, boot_id: Option<&str>) -> ChildRecord {
    record.boot_id = boot_id.map(str::to_string);
    record
}

/// The current boot's id cannot be read; its time can.
fn boot_id_unreadable() -> Boot {
    Boot {
        id: None,
        time: Some(1),
    }
}

fn assert_refused_with(pid: u32, reason: &str) {
    let lines = log_lines_about(pid);
    assert!(
        lines
            .iter()
            .any(|l| l.contains(" INFO ") && l.contains(reason)),
        "the refusal is logged at info with `{reason}`; got {lines:?}"
    );
}

#[test]
fn a_record_from_before_this_boot_never_signals_a_group_that_now_holds_its_id() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let group = LeaderlessGroup::new(dir.path());
    // The boot id is this host's real one, so only the wall clock can refuse it.
    let mut record = recorded_in(
        run_record(group.pid),
        nostromo::ipc::orphans::boot_id().as_deref(),
    );
    record.started_at = 1_000_000_000; // older than any boot of the test host
    write(&ledger, dead_pid(), vec![record]);

    // The real boot: the sweep as the daemon runs it.
    let report = sweep(&ledger, Duration::from_secs(1));

    assert!(
        !is_gone(group.sleeper),
        "an unrelated group was killed on the strength of a pre-boot record"
    );
    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 1);
    assert_refused_with(group.pid, "recorded before this boot");
}

#[test]
fn a_run_recorded_in_this_boot_is_ended_whether_its_leader_lives_or_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut live = Started::quiet_sleeper();
    let live_ledger = run_ledger_in(dir.path());
    write(&live_ledger, dead_pid(), vec![run_record(live.pid)]);
    // The boot began an hour ago; the record is from a minute ago, with this boot's id.
    let report = sweep_reaping_in(
        &live_ledger,
        Duration::from_secs(1),
        &mut [&mut live],
        || boot_at(now() - 3600),
    );
    assert_eq!(report.terminated, vec![live.pid]);
    wait_until("the run to be gone", || live.try_reap());

    let group = LeaderlessGroup::new(dir.path());
    let ledger = dir.path().join("second").join("run-processes.json");
    write(&ledger, dead_pid(), vec![run_record(group.pid)]);
    let report = sweep_with_boot(&ledger, Duration::from_secs(1), || boot_at(now() - 3600));
    assert_eq!(report.terminated, vec![group.pid]);
    assert_eq!(report.dropped, 0);
    wait_until("the leaderless group's sleeper to be gone", || {
        is_gone(group.sleeper)
    });
}

#[test]
fn the_real_boot_id_of_this_host_ends_a_run_recorded_under_it() {
    // No injection: the id the daemon's ledger stores and the id its sweep reads are
    // the same function, on whichever OS the suite runs on.
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut run = Started::quiet_sleeper();
    let recorder = ChildLedger::new(ledger.clone());
    recorder.record_run(run.pid);
    // The recorder's file names this process as its daemon, which is alive; say it died.
    let mut file = read_ledger_file(&ledger).unwrap();
    file.daemon_pid = dead_pid();
    write_ledger_file(&ledger, &file).unwrap();

    let report = sweep_reaping_in(
        &ledger,
        Duration::from_secs(1),
        &mut [&mut run],
        Boot::current,
    );

    assert_eq!(report.terminated, vec![run.pid]);
    wait_until("the run to be gone", || run.try_reap());
}

#[test]
fn a_run_recorded_in_another_boot_is_not_signalled_even_when_every_other_fact_fits() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut live = Started::quiet_sleeper();
    let group = LeaderlessGroup::new(dir.path());
    // `started_at` is now, so the wall clock alone would accept both: a previous boot
    // whose clock ran ahead, or a reboot within the tolerance.
    write(
        &ledger,
        dead_pid(),
        vec![
            recorded_in(run_record(live.pid), Some("another-boot")),
            recorded_in(run_record(group.pid), Some("another-boot")),
        ],
    );

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), test_boot);

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 2);
    live.assert_untouched("a record from another boot");
    assert!(!is_gone(group.sleeper), "a record from another boot");
    assert!(!ledger.exists(), "the record is dropped");
    assert_refused_with(live.pid, "recorded in another boot");
    assert_refused_with(group.pid, "recorded in another boot");
}

#[test]
fn a_run_with_no_boot_id_recorded_is_not_signalled() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut live = Started::quiet_sleeper();
    let group = LeaderlessGroup::new(dir.path());
    write(
        &ledger,
        dead_pid(),
        vec![
            recorded_in(run_record(live.pid), None),
            recorded_in(run_record(group.pid), None),
        ],
    );

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), test_boot);

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 2);
    live.assert_untouched("a record from an older daemon");
    assert!(!is_gone(group.sleeper), "a record from an older daemon");
    assert!(!ledger.exists());
    assert_refused_with(live.pid, "no boot id recorded");
}

#[test]
fn with_the_current_boot_id_unreadable_no_run_is_signalled_and_every_record_is_dropped() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut live = Started::quiet_sleeper();
    let group = LeaderlessGroup::new(dir.path());
    write(
        &ledger,
        dead_pid(),
        vec![run_record(live.pid), run_record(group.pid)],
    );

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), boot_id_unreadable);

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 2);
    live.assert_untouched("an unknown boot id");
    assert!(!is_gone(group.sleeper), "an unknown boot id");
    assert!(!ledger.exists());
    assert_refused_with(live.pid, "boot id unknown");
}

#[test]
fn the_wall_clock_refuses_on_its_own_when_the_ids_match() {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut run = Started::quiet_sleeper();
    // Everything else about the record is right: this boot's id, the leader lives, leads
    // its group and started when the record says. Only the boot time is later than the record.
    write(&ledger, dead_pid(), vec![run_record(run.pid)]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), || boot_at(now() + 3600));

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 1);
    run.assert_untouched("a record from before this boot");
    assert!(!ledger.exists());
    assert_refused_with(run.pid, "recorded before this boot");
}

#[test]
fn with_the_boot_time_unreadable_the_wall_clock_check_refuses_too() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = run_ledger_in(dir.path());
    let mut run = Started::quiet_sleeper();
    write(&ledger, dead_pid(), vec![run_record(run.pid)]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), || Boot {
        id: Some(TEST_BOOT_ID.into()),
        time: None,
    });

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 1);
    run.assert_untouched("an unknown boot time");
}

#[test]
fn a_cli_recorded_in_this_boot_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cli, script, _) = Started::script(dir.path(), "new", LEADER_WITH_BG);
    let ledger = dir.path().join("child-processes.json");
    write(&ledger, dead_pid(), vec![cli_record(&cli, &script)]);

    let after = sweep_reaping_in(&ledger, Duration::from_secs(3), &mut [&mut cli], || {
        boot_at(now() - 3600)
    });

    assert_eq!(after.terminated, vec![cli.pid]);
    wait_until("the CLI to be gone", || cli.try_reap());
}

/// A CLI with a record that must not be acted on, swept under the current boot `boot`.
fn assert_cli_refused(record_boot_id: Option<&str>, boot: fn() -> Boot, reason: &str) {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let (mut cli, script, _) = Started::script(dir.path(), "old", LEADER_WITH_BG);
    let ledger = dir.path().join("child-processes.json");
    let record = recorded_in(cli_record(&cli, &script), record_boot_id);
    write(&ledger, dead_pid(), vec![record]);

    let report = sweep_with_boot(&ledger, Duration::from_secs(1), boot);

    assert_eq!(report.terminated, Vec::<u32>::new());
    assert_eq!(report.dropped, 1);
    cli.assert_untouched(reason);
    assert!(!ledger.exists());
    assert_refused_with(cli.pid, reason);
}

#[test]
fn a_cli_recorded_in_another_boot_is_not_signalled() {
    assert_cli_refused(Some("another-boot"), test_boot, "recorded in another boot");
}

#[test]
fn a_cli_with_no_boot_id_recorded_is_not_signalled() {
    assert_cli_refused(None, test_boot, "no boot id recorded");
}

#[test]
fn with_the_current_boot_id_unreadable_no_cli_is_signalled() {
    assert_cli_refused(Some(TEST_BOOT_ID), boot_id_unreadable, "boot id unknown");
}

#[test]
fn a_cli_whose_record_predates_the_boot_is_not_signalled_by_the_wall_clock_alone() {
    assert_cli_refused(
        Some(TEST_BOOT_ID),
        || boot_at(now() + 3600),
        "recorded before this boot",
    );
}

// ── the ledger stores the boot id with every record ──────────────────────────

#[test]
fn every_record_the_ledger_writes_carries_its_boot_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.json");
    let ledger = ChildLedger::with_boot_id(path.clone(), Some("boot-xyz".into()));

    ledger.record_run(4_000_001);
    ledger.record(4_000_002, true, Path::new("/bin/sh"));

    let file = read_ledger_file(&path).unwrap();
    assert_eq!(file.children.len(), 2);
    assert!(file.children.iter().any(|r| r.run));
    assert!(file.children.iter().any(|r| !r.run));
    for rec in &file.children {
        assert_eq!(rec.boot_id.as_deref(), Some("boot-xyz"), "{rec:?}");
    }
}

#[test]
fn a_ledger_made_the_ordinary_way_stores_this_hosts_real_boot_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.json");

    ChildLedger::new(path.clone()).record_run(4_000_003);

    let file = read_ledger_file(&path).unwrap();
    let real = nostromo::ipc::orphans::boot_id().expect("the host's boot id is readable");
    assert_eq!(file.children[0].boot_id.as_deref(), Some(real.as_str()));
}

#[test]
fn a_record_an_older_daemon_wrote_reads_back_with_no_boot_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.json");
    std::fs::write(
        &path,
        r#"{"version":1,"daemon_pid":7,"marker":"m","children":[
            {"pid":5,"pgid":5,"own_group":true,"started_at":1700000000,
             "marker":"m","program":"","run":true}]}"#,
    )
    .unwrap();

    let file = read_ledger_file(&path).expect("an older record is still readable");

    assert_eq!(file.children[0].boot_id, None);
}

#[test]
fn the_sweep_runs_before_the_daemon_can_accept_a_run() {
    // The sweep must see a daemon with no runs and no run ledger yet. It is a call
    // in `nostromd`'s start-up, so the order of that file is the guarantee.
    let main = include_str!("../src/bin/nostromd.rs");
    let at = |needle: &str| {
        main.find(needle)
            .unwrap_or_else(|| panic!("nostromd.rs no longer contains `{needle}`"))
    };
    let sweep = at("nostromo::ipc::orphans::sweep(");
    for later in ["TerminalManager::new(", "set_run_ledger(", "Server::bind("] {
        assert!(
            sweep < at(later),
            "the orphan sweep must run before `{later}`"
        );
    }
}
