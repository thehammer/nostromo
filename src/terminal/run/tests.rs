//! Unit tests of the runner (see the module docs).
//!
//! These drive a [`RunManager`] directly, with real processes in a temp dir.
//! The "shell" is a tiny script that checks it was called `-l -c <script>`,
//! counts the invocation, sets a variable a login shell's profile would set,
//! and hands the script to `/bin/sh` (dash on the Linux sandbox: no bashisms
//! here). Nothing depends on the machine's own shell configuration.
//!
//! What a run does over the wire, who may start one and what the audit file
//! holds are covered in `tests/run_command.rs` and `tests/run_command_privacy.rs`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use super::{RunLimits, RunManager, RunRefusal, RunStart, Shell};
use crate::ipc::orphans::{read_ledger_file, ChildLedger, ChildRecord, Target};
use crate::ipc::protocol::{
    RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg,
};
use crate::terminal::access::tests::cap;
use crate::terminal::audit::AuditLog;
use crate::terminal::session::SignalOps;

const WAIT: Duration = Duration::from_secs(20);
const CONN: &str = "ui-1";
const TAG: &str = "focus-a";
const OTHER_TAG: &str = "focus-b";

/// Short limits so a stop, a timeout or a shutdown does not take seconds.
fn quick_limits() -> RunLimits {
    RunLimits {
        timeout: Duration::from_secs(120),
        stop_grace: Duration::from_millis(300),
        flush_every: Duration::from_millis(20),
        shutdown_grace: Duration::from_millis(300),
        ..RunLimits::default()
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Is `pid` a live process (a zombie is dead)?
fn alive(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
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

fn pid_from(path: &Path) -> Option<i32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every audit line, rotated files included.
fn audit_lines(path: &Path) -> Vec<Value> {
    let dir = path.parent().unwrap();
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    files
        .iter()
        .flat_map(|f| {
            fs::read_to_string(f)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect()
}

fn audit_text(path: &Path) -> String {
    let dir = path.parent().unwrap();
    let mut text = String::new();
    for e in fs::read_dir(dir).unwrap().flatten() {
        text.push_str(&fs::read_to_string(e.path()).unwrap_or_default());
    }
    text
}

/// What a `run_command_finished` frame said.
#[derive(Debug, Clone)]
struct Fin {
    outcome: RunOutcome,
    exit_code: Option<i32>,
    duration_ms: u64,
    output: RunOutputWire,
}

fn fin_of(log: &[ServerMsg], id: &str) -> Option<Fin> {
    log.iter().find_map(|m| match m {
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
    })
}

/// A whole snapshot as a connection receives it: the `runs` it delivered (in
/// the order sent), and the ids a `RunCommandRunError` named instead.
#[derive(Debug)]
struct Snap {
    runs: Vec<RunInfoWire>,
    failed: Vec<String>,
}

/// Read the snapshot at the front of `rx`: `Begin {runs: N}`, exactly N run or
/// error frames, then `End {delivered, failed}` with `delivered + failed == N`
/// and the counts true. Panics on anything else in between (nothing may be
/// interleaved).
fn read_snapshot(rx: &mut UnboundedReceiver<ServerMsg>) -> Snap {
    let begin = rx
        .try_recv()
        .expect("a snapshot begins as a connection attaches");
    let ServerMsg::RunCommandSnapshotBegin { runs: n } = begin else {
        panic!("expected RunCommandSnapshotBegin first, got {begin:?}");
    };
    let mut snap = Snap {
        runs: Vec::new(),
        failed: Vec::new(),
    };
    for i in 0..n {
        match rx.try_recv() {
            Ok(ServerMsg::RunCommandSnapshotRun { run }) => snap.runs.push(run),
            Ok(ServerMsg::RunCommandRunError { run_id, code }) => {
                assert_eq!(code, "frame_too_large");
                snap.failed.push(run_id);
            }
            other => panic!("snapshot frame {i} of {n}: expected a run or an error, got {other:?}"),
        }
    }
    match rx.try_recv() {
        Ok(ServerMsg::RunCommandSnapshotEnd { delivered, failed }) => {
            assert_eq!(delivered, snap.runs.len() as u64, "End.delivered is true");
            assert_eq!(failed, snap.failed.len() as u64, "End.failed is true");
            assert_eq!(delivered + failed, n, "End adds up to Begin");
        }
        other => panic!("expected RunCommandSnapshotEnd after {n} frames, got {other:?}"),
    }
    snap
}

#[derive(Default)]
struct Setup {
    limits: Option<RunLimits>,
    signals: Option<SignalOps>,
    audit_unavailable: bool,
    shell: Option<PathBuf>,
}

/// A manager with one `run_command_ui` connection attached (its frames are
/// collected in `log`), a fake login shell and a real audit file.
struct Rig {
    dir: TempDir,
    /// Canonical path of the directory scripts run in.
    work: PathBuf,
    invocations: PathBuf,
    audit_path: PathBuf,
    mgr: RunManager,
    rx: UnboundedReceiver<ServerMsg>,
    log: Vec<ServerMsg>,
}

impl Drop for Rig {
    /// No test leaves a process behind.
    fn drop(&mut self) {
        self.mgr.shutdown();
    }
}

impl Rig {
    fn new() -> Self {
        Self::with(Setup::default())
    }

    fn with_limits(limits: RunLimits) -> Self {
        Self::with(Setup {
            limits: Some(limits),
            ..Setup::default()
        })
    }

    fn with(setup: Setup) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        let invocations = root.join("invocations");
        let shell = root.join("login-shell");
        fs::write(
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
        .unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
        let audit_path = root.join("audit").join("terminal.jsonl");
        let audit = if setup.audit_unavailable {
            AuditLog::unavailable()
        } else {
            AuditLog::open(&audit_path).expect("open the audit log")
        };
        let mgr = RunManager::new(
            audit,
            setup.limits.unwrap_or_else(quick_limits),
            Shell::Fixed(setup.shell.unwrap_or(shell)),
            setup.signals.unwrap_or_else(SignalOps::real),
        );
        let (tx, rx) = unbounded_channel();
        mgr.attach_conn(CONN, tx);
        Rig {
            dir,
            work,
            invocations,
            audit_path,
            mgr,
            rx,
            log: Vec::new(),
        }
    }

    fn request(&self, tag: &str, script: &str) -> RunStart {
        RunStart {
            client_request_id: Some("req-1".into()),
            tag: tag.into(),
            script: script.into(),
            cwd: Some(self.work.display().to_string()),
            gesture: RunGesture::Modal,
            source: RunSource::Typed,
            audit_tag: tag.into(),
            offer_id: None,
            edited_from_offer: None,
        }
    }

    fn start(&self, tag: &str, script: &str) -> Result<String, RunRefusal> {
        self.mgr
            .start(&cap(), CONN, true, self.request(tag, script))
    }

    fn start_ok(&self, script: &str) -> String {
        self.start(TAG, script)
            .unwrap_or_else(|r| panic!("the start was refused: {}", r.code()))
    }

    fn stop(&self, id: &str) -> bool {
        self.mgr.stop(&cap(), CONN, id)
    }

    fn pump(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.log.push(m);
        }
    }

    fn wait(&mut self, what: &str, f: impl Fn(&[ServerMsg]) -> bool) {
        let end = Instant::now() + WAIT;
        loop {
            self.pump();
            if f(&self.log) {
                return;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}; frames so far: {}",
                self.summary()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn summary(&self) -> String {
        self.log
            .iter()
            .map(|m| match m {
                ServerMsg::RunCommandStarted { .. } => "started",
                ServerMsg::RunCommandOutput { .. } => "output",
                ServerMsg::RunCommandFinished { .. } => "finished",
                ServerMsg::RunCommandRefused { .. } => "refused",
                ServerMsg::RunCommandSnapshotBegin { .. } => "snapshot_begin",
                ServerMsg::RunCommandSnapshotRun { .. } => "snapshot_run",
                ServerMsg::RunCommandSnapshotEnd { .. } => "snapshot_end",
                ServerMsg::RunCommandRunError { .. } => "run_error",
                _ => "other",
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn finished(&mut self, id: &str) -> Fin {
        let id = id.to_string();
        self.wait("a run_command_finished frame", |log| {
            fin_of(log, &id).is_some()
        });
        fin_of(&self.log, &id).unwrap()
    }

    /// Start `script` in `TAG` and wait for it to finish.
    fn run(&mut self, script: &str) -> Fin {
        let id = self.start_ok(script);
        self.finished(&id)
    }

    /// The live text of `id` so far.
    fn live_text(&self, id: &str) -> String {
        self.log
            .iter()
            .filter_map(|m| match m {
                ServerMsg::RunCommandOutput { run_id, text, .. } if run_id == id => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect()
    }

    fn invocation_count(&self) -> usize {
        fs::read_to_string(&self.invocations)
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn audit(&self) -> Vec<Value> {
        audit_lines(&self.audit_path)
    }

    fn running(&self) -> usize {
        self.mgr
            .snapshot()
            .iter()
            .filter(|r| r.outcome.is_none())
            .count()
    }
}

const FLOOD: &str = "awk 'BEGIN { for (i = 1; i <= 100000; i++) print \"line \" i }'";

fn flood_bytes() -> u64 {
    (1..=100_000u64)
        .map(|i| format!("line {i}\n").len() as u64)
        .sum()
}

// ── R1-1 .. R1-3: what is run, and how ───────────────────────────────────────

#[test]
fn a_multi_line_script_runs_once_as_one_login_shell_invocation() {
    let mut rig = Rig::new();
    let fin = rig.run("echo one\necho two\nexit 3");
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(fin.exit_code, Some(3));
    // The fake shell answers a wrong command line with "FAKE-SHELL-BAD-ARGV".
    assert_eq!(fin.output.head, "one\ntwo\n");
    assert_eq!(
        rig.invocation_count(),
        1,
        "the whole script is one `<shell> -l -c <script>` invocation"
    );
}

#[test]
fn the_script_runs_in_the_requested_directory() {
    let mut rig = Rig::new();
    let fin = rig.run("pwd");
    assert_eq!(fin.output.head, format!("{}\n", rig.work.display()));
}

#[test]
fn with_no_directory_the_script_runs_in_the_home_directory() {
    let mut rig = Rig::new();
    let home = fs::canonicalize(crate::terminal::home_dir()).expect("the home directory exists");
    let mut req = rig.request(TAG, "pwd");
    req.cwd = None;
    let id = rig.mgr.start(&cap(), CONN, true, req).expect("started");
    let fin = rig.finished(&id);
    assert_eq!(fin.output.head, format!("{}\n", home.display()));
}

#[test]
fn the_environment_has_a_login_profiles_variable_and_the_terminal_identity() {
    let mut rig = Rig::new();
    let fin = rig.run("echo \"$PROFVAR|$TERM|$TERM_PROGRAM\"; test -n \"$LANG\" && echo lang-set");
    assert_eq!(fin.output.head, "fromprofile|dumb|Nostromo\nlang-set\n");
}

#[test]
fn stdin_is_empty_so_a_read_finishes_at_once() {
    let mut rig = Rig::new();
    let started = Instant::now();
    let fin = rig.run("read x; echo \"got:$x\"");
    assert_eq!(fin.output.head, "got:\n");
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a read on an empty stdin must not wait"
    );
}

#[test]
fn stdout_and_stderr_come_back_in_the_order_they_were_printed() {
    let mut rig = Rig::new();
    let fin = rig.run("echo a; echo b >&2; echo c; echo d >&2; echo e");
    assert_eq!(fin.output.head, "a\nb\nc\nd\ne\n");
}

// ── R1-4: the frames, in order ───────────────────────────────────────────────

#[test]
fn a_run_is_started_then_finished_exactly_once_and_started_echoes_the_request() {
    let mut rig = Rig::new();
    let id = rig.start_ok("echo hi");
    rig.finished(&id);
    rig.pump();
    let kinds: Vec<&str> = rig
        .log
        .iter()
        .filter_map(|m| match m {
            ServerMsg::RunCommandStarted { .. } => Some("started"),
            ServerMsg::RunCommandFinished { .. } => Some("finished"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["started", "finished"]);
    let started = rig
        .log
        .iter()
        .find_map(|m| match m {
            ServerMsg::RunCommandStarted {
                run_id,
                client_request_id,
                tag,
                script,
                cwd,
                gesture,
                source,
                ..
            } => Some((
                run_id,
                client_request_id,
                tag,
                script,
                cwd,
                *gesture,
                *source,
            )),
            _ => None,
        })
        .unwrap();
    assert_eq!(started.0, &id);
    assert_eq!(started.1.as_deref(), Some("req-1"));
    assert_eq!(started.2, TAG);
    assert_eq!(started.3, "echo hi");
    assert_eq!(started.4, &rig.work.display().to_string());
    assert_eq!(started.5, RunGesture::Modal);
    assert_eq!(started.6, RunSource::Typed);
}

#[test]
fn output_reaches_the_starting_connection_within_a_second_with_the_default_flush() {
    let mut rig = Rig::with_limits(RunLimits::default());
    let id = rig.start_ok("echo first-line; sleep 600");
    let begun = Instant::now();
    let want = id.clone();
    rig.wait("the first live output", |log| {
        log.iter().any(|m| {
            matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. }
                if *run_id == want && text.contains("first-line"))
        })
    });
    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "live output took {:?}",
        begun.elapsed()
    );
    assert!(
        fin_of(&rig.log, &id).is_none(),
        "the command is still running"
    );
    assert!(rig.stop(&id));
    rig.finished(&id);
}

#[test]
fn a_burst_of_lines_is_coalesced_into_far_fewer_frames_in_order() {
    let mut rig = Rig::with_limits(RunLimits {
        flush_every: Duration::from_millis(250),
        ..quick_limits()
    });
    let id = rig.start_ok("i=0; while [ $i -lt 300 ]; do echo \"row $i\"; i=$((i+1)); done");
    let fin = rig.finished(&id);
    rig.pump();
    let frames = rig
        .log
        .iter()
        .filter(|m| matches!(m, ServerMsg::RunCommandOutput { run_id, .. } if *run_id == id))
        .count();
    let live = rig.live_text(&id);
    let expected: String = (0..300).map(|i| format!("row {i}\n")).collect();
    assert_eq!(fin.output.head, expected);
    // Live text, when any was sent before the run ended, is the output so far.
    assert!(
        expected.starts_with(&live),
        "live text is a prefix of the output"
    );
    assert!(frames < 60, "300 lines in {frames} frames is not coalesced");
}

#[test]
fn a_multibyte_character_split_across_reads_is_never_garbled_in_live_frames() {
    // 1,001-byte frames cannot all end on a two-byte character boundary.
    let mut rig = Rig::with_limits(RunLimits {
        max_frame_bytes: 1001,
        ..quick_limits()
    });
    let id = rig.start_ok(
        "awk 'BEGIN { for (i = 0; i < 300; i++) { for (j = 0; j < 100; j++) printf \"\\303\\251\"; printf \"\\n\" } }'",
    );
    let fin = rig.finished(&id);
    rig.pump();
    let live = rig.live_text(&id);
    assert!(!live.contains('\u{fffd}'), "a split character was replaced");
    assert!(!fin.output.head.contains('\u{fffd}'));
    assert!(live.chars().all(|c| c == 'é' || c == '\n'));
    assert_eq!(fin.output.head.chars().filter(|c| *c == 'é').count(), 30000);
}

// ── R1-5: how a run ends ─────────────────────────────────────────────────────

#[test]
fn a_finished_run_reports_its_outcome_exit_code_and_duration() {
    let mut rig = Rig::new();
    let ok = rig.run("true");
    assert_eq!((ok.outcome, ok.exit_code), (RunOutcome::Exit, Some(0)));
    let failed = rig.run("false");
    assert_eq!(
        (failed.outcome, failed.exit_code),
        (RunOutcome::Exit, Some(1))
    );
    let slow = rig.run("sleep 0.3");
    assert!(
        slow.duration_ms >= 250 && slow.duration_ms < 15_000,
        "duration_ms was {}",
        slow.duration_ms
    );
    // A shell a signal ended has no exit code.
    let killed = rig.run("kill -9 $$");
    assert_eq!(killed.outcome, RunOutcome::Exit);
    assert_eq!(killed.exit_code, None);
}

#[test]
fn a_missing_shell_is_reported_as_could_not_start_not_as_a_refusal() {
    let mut rig = Rig::with(Setup {
        shell: Some(PathBuf::from("/nonexistent/no-such-shell")),
        ..Setup::default()
    });
    let id = rig.start_ok("echo never");
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::CouldNotStart);
    assert_eq!(fin.exit_code, None);
    assert_eq!(fin.output, RunOutputWire::default());
    let kinds: Vec<&str> = rig
        .log
        .iter()
        .filter_map(|m| match m {
            ServerMsg::RunCommandStarted { .. } => Some("started"),
            ServerMsg::RunCommandFinished { .. } => Some("finished"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["started", "finished"]);
    // It is a finished record like any other, and both ends were audited.
    assert_eq!(rig.mgr.snapshot().len(), 1);
    let audit = rig.audit();
    assert!(audit.iter().any(|l| l["event"] == "run_started"));
    assert!(audit
        .iter()
        .any(|l| l["event"] == "run_finished" && l["outcome"] == "could_not_start"));
}

#[test]
fn a_working_directory_that_cannot_be_entered_is_could_not_start() {
    // A directory that passed the existence check but cannot be entered at
    // spawn time (as one removed in between would be). Root enters anything.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: running as root, mode 000 does not stop chdir");
        return;
    }
    let mut rig = Rig::new();
    let locked = rig.work.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let mut req = rig.request(TAG, "echo never");
    req.cwd = Some(locked.display().to_string());
    let started = rig.mgr.start(&cap(), CONN, true, req);
    // Put the mode back so the temp dir can be removed.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let id = started.expect("start still returns Ok");
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::CouldNotStart);
}

// ── R1-6, R1-7: stop and timeout ─────────────────────────────────────────────

#[test]
fn stopping_a_long_command_ends_it_within_six_seconds_as_stopped() {
    let mut rig = Rig::with_limits(RunLimits::default());
    let id = rig.start_ok("sleep 600");
    let want = id.clone();
    rig.wait("the start", |log| {
        log.iter()
            .any(|m| matches!(m, ServerMsg::RunCommandStarted { run_id, .. } if *run_id == want))
    });
    let asked = Instant::now();
    assert!(rig.stop(&id), "stopping a running run is accepted");
    let fin = rig.finished(&id);
    assert!(
        asked.elapsed() < Duration::from_secs(6),
        "took {:?}",
        asked.elapsed()
    );
    assert_eq!(fin.outcome, RunOutcome::Stopped);
}

#[test]
fn a_command_that_ignores_interrupts_is_killed_after_the_grace_and_nothing_survives() {
    let mut rig = Rig::new();
    let pidfile = rig.file("sleeper.pid");
    let id = rig.start_ok(&format!(
        "trap '' INT\nsleep 600 &\necho $! > '{}'\nwait",
        pidfile.display()
    ));
    wait_until("the sleeper to exist", || pid_from(&pidfile).is_some());
    let sleeper = pid_from(&pidfile).unwrap();
    assert!(alive(sleeper));
    let asked = Instant::now();
    assert!(rig.stop(&id));
    let fin = rig.finished(&id);
    let took = asked.elapsed();
    assert_eq!(fin.outcome, RunOutcome::Stopped);
    assert!(took < Duration::from_secs(6), "took {took:?}");
    assert!(
        took >= Duration::from_millis(250),
        "an ignored interrupt should only end at the SIGKILL after the grace, took {took:?}"
    );
    wait_until("the sleeper to be gone", || !alive(sleeper));
}

#[test]
fn a_stop_signals_the_run_s_group_with_an_interrupt_first() {
    let sent: Arc<Mutex<Vec<(Target, i32)>>> = Arc::default();
    let rec = Arc::clone(&sent);
    let signals = SignalOps::with(
        |pid| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 },
        move |target, sig| {
            rec.lock().unwrap().push((target, sig));
            target.signal(sig);
        },
    );
    let mut rig = Rig::with(Setup {
        signals: Some(signals),
        ..Setup::default()
    });
    let id = rig.start_ok("sleep 600");
    wait_until("the process to start", || rig.invocation_count() == 1);
    assert!(rig.stop(&id));
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::Stopped);
    let sent = sent.lock().unwrap();
    let first = sent.first().expect("a signal was sent");
    assert!(
        matches!(first.0, Target::Group(_)) && first.1 == libc::SIGINT,
        "the first signal is SIGINT to the group, got {first:?}"
    );
}

/// A probe that always says "still ours": what a recycled pid looks like.
fn recycled_pid_probe(_pid: u32) -> bool {
    true
}

#[test]
fn a_stop_after_the_shell_was_reaped_signals_nothing_even_if_its_pid_looks_live() {
    let sent: Arc<Mutex<Vec<(Target, i32)>>> = Arc::default();
    let rec = Arc::clone(&sent);
    // The probe lies (the pid "is still ours" after the reap, as if the kernel
    // had given it to a stranger) and nothing is really signalled.
    let signals = SignalOps::with(recycled_pid_probe, move |target, sig| {
        rec.lock().unwrap().push((target, sig));
    });
    let mut rig = Rig::with(Setup {
        signals: Some(signals),
        ..Setup::default()
    });
    // The shell exits at once; its backgrounded child, which the recorder
    // never kills, keeps the output pipe open, so the run stays "running" for
    // the drain wait (about a second) after its shell was reaped.
    let id = rig.start_ok("sleep 4 &\necho started");
    wait_until("the signal sent to the leftover group", || {
        !sent.lock().unwrap().is_empty()
    });
    let leader = match sent.lock().unwrap()[0] {
        (Target::Group(pid), sig) => {
            assert_eq!(
                sig,
                libc::SIGKILL,
                "the leftover group is swept with SIGKILL"
            );
            pid
        }
        other => panic!("expected a group signal, got {other:?}"),
    };
    wait_until("the shell to be reaped", || {
        // SAFETY: signal 0 only probes. The leader's pid is gone once reaped.
        unsafe { libc::kill(leader as libc::pid_t, 0) != 0 }
    });
    let before = sent.lock().unwrap().len();
    assert!(
        rig.stop(&id),
        "the run must still be running here (draining), or this test proves nothing"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        sent.lock().unwrap().len(),
        before,
        "a stop after the reap sent {:?}",
        &sent.lock().unwrap()[before..]
    );
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::Stopped);
    assert_eq!(
        sent.lock().unwrap().len(),
        before,
        "nothing after the finish either"
    );
    // Clean up the child the recorder did not kill.
    Target::Group(leader).signal(libc::SIGKILL);
}

#[test]
fn a_command_still_running_at_the_timeout_ends_as_timed_out() {
    let mut rig = Rig::with_limits(RunLimits {
        timeout: Duration::from_millis(400),
        ..quick_limits()
    });
    let started = Instant::now();
    let id = rig.start_ok("sleep 600");
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::TimedOut);
    assert!(started.elapsed() >= Duration::from_millis(350));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_command_that_finishes_before_the_timeout_is_not_timed_out() {
    let mut rig = Rig::with_limits(RunLimits {
        timeout: Duration::from_secs(30),
        ..quick_limits()
    });
    let fin = rig.run("echo quick");
    assert_eq!(fin.outcome, RunOutcome::Exit);
}

#[test]
fn stopping_an_unknown_or_finished_run_changes_nothing() {
    let mut rig = Rig::new();
    assert!(!rig.stop("no-such-run"));
    let id = rig.start_ok("echo done");
    let fin = rig.finished(&id);
    assert!(!rig.stop(&id), "a finished run is not stopped again");
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(rig.mgr.snapshot().len(), 1);
}

// ── R1-8: floods ─────────────────────────────────────────────────────────────

#[test]
fn a_hundred_thousand_lines_keep_a_head_and_tail_within_the_budget_and_count_the_rest() {
    let mut rig = Rig::with_limits(RunLimits {
        stop_grace: Duration::from_millis(300),
        ..RunLimits::default()
    });
    let limits = rig.mgr.limits().clone();
    let id = rig.start_ok(FLOOD);
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let head_lines = fin.output.head.lines().count() as u64;
    let tail_lines = fin.output.tail.lines().count() as u64;
    assert!(
        head_lines + tail_lines <= limits.max_lines as u64,
        "{} lines kept",
        head_lines + tail_lines
    );
    assert!(fin.output.head.len() + fin.output.tail.len() <= limits.max_bytes);
    assert_eq!(
        head_lines + tail_lines + fin.output.omitted_lines,
        100_000,
        "kept + omitted must be exactly what was printed"
    );
    assert!(fin.output.head.starts_with("line 1\n"));
    assert!(fin.output.tail.ends_with("line 100000\n"));
    // The retained record is the same.
    let record = rig
        .mgr
        .snapshot()
        .into_iter()
        .find(|r| r.run_id == id)
        .unwrap();
    assert_eq!(record.output, fin.output);
    // The audit holds the true counts of the raw output. The line is appended
    // just after the frame goes out, so wait for it rather than look once.
    wait_until("run_finished audited", || {
        rig.audit().iter().any(|l| l["event"] == "run_finished")
    });
    let finished = rig
        .audit()
        .into_iter()
        .find(|l| l["event"] == "run_finished")
        .expect("run_finished audited");
    assert_eq!(finished["output_lines"], 100_000);
    assert_eq!(finished["output_bytes"], flood_bytes());
}

#[test]
fn a_flood_keeps_the_live_stream_itself_bounded() {
    let mut rig = Rig::with_limits(RunLimits {
        stop_grace: Duration::from_millis(300),
        ..RunLimits::default()
    });
    let limits = rig.mgr.limits().clone();
    let id = rig.start_ok(FLOOD);
    let fin = rig.finished(&id);
    rig.pump();
    let live = rig.live_text(&id);
    // The live view holds half the output budget (plus at most a read chunk).
    assert!(
        live.len() <= limits.max_bytes / 2 + 8 * 1024,
        "live text was {} bytes",
        live.len()
    );
    // The live view is the start of the output (the finished frame carries the
    // rest), so it and the head are prefixes of each other.
    assert!(
        live.starts_with(&fin.output.head) || fin.output.head.starts_with(&live),
        "the live view is not the start of the output"
    );
    let mut last_omitted = 0;
    let mut frames = 0;
    for m in &rig.log {
        if let ServerMsg::RunCommandOutput {
            run_id,
            text,
            omitted_lines,
        } = m
        {
            if *run_id != id {
                continue;
            }
            frames += 1;
            assert!(
                text.len() <= limits.max_frame_bytes,
                "a frame of {} bytes",
                text.len()
            );
            assert!(
                *omitted_lines >= last_omitted,
                "omitted_lines went backwards"
            );
            assert!(*omitted_lines <= 100_000);
            last_omitted = *omitted_lines;
        }
    }
    assert!(frames < 500, "{frames} live frames for one flood");
}

#[test]
fn one_endless_line_is_bounded_and_counted() {
    let mut rig = Rig::new();
    let id = rig.start_ok("awk 'BEGIN { for (i = 0; i < 2000000; i++) printf \"x\" }'");
    let fin = rig.finished(&id);
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let limits = rig.mgr.limits().clone();
    assert!(fin.output.head.len() + fin.output.tail.len() <= limits.max_bytes);
    let finished = rig
        .audit()
        .into_iter()
        .find(|l| l["event"] == "run_finished")
        .unwrap();
    // The counts are of what the sanitiser let through: the line is cut at the
    // line cap (a eighth of the byte budget), the marker included in it, and
    // the rest of the 2,000,000 bytes is dropped, not counted.
    let line_cap = limits.max_bytes / 8;
    assert_eq!(finished["output_bytes"], line_cap);
    assert_eq!(finished["output_lines"], 1);
    let kept = format!("{}{}", fin.output.head, fin.output.tail);
    assert_eq!(kept.len(), line_cap);
    assert!(
        kept.ends_with("… [line cut]"),
        "{:?}",
        &kept[kept.len() - 20..]
    );
}

// ── R1-9: three at a time per focus ──────────────────────────────────────────

#[test]
fn a_fourth_running_command_in_one_focus_is_refused_and_starts_nothing() {
    let rig = Rig::new();
    let ids: Vec<String> = (0..3).map(|_| rig.start_ok("sleep 600")).collect();
    wait_until("three shells", || rig.invocation_count() == 3);
    let refusal = rig
        .start(TAG, "echo fourth")
        .expect_err("the fourth is refused");
    assert_eq!(refusal.code(), "run_limit_reached");
    assert_eq!(
        refusal.detail(),
        "3 commands are already running in this focus"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.invocation_count(), 3, "a refused run starts no process");
    assert_eq!(rig.mgr.snapshot().len(), 3, "and leaves no record");
    // A different focus is unaffected.
    let other = rig
        .start(OTHER_TAG, "sleep 600")
        .expect("another focus may start");
    assert_eq!(rig.running(), 4);
    for id in ids.iter().chain(std::iter::once(&other)) {
        assert!(rig.stop(id));
    }
}

#[test]
fn a_finished_run_no_longer_counts_toward_the_limit() {
    let mut rig = Rig::new();
    let ids: Vec<String> = (0..3).map(|_| rig.start_ok("sleep 600")).collect();
    assert!(rig.start(TAG, "echo x").is_err());
    assert!(rig.stop(&ids[0]));
    rig.finished(&ids[0]);
    let again = rig
        .start(TAG, "echo fits now")
        .expect("a slot is free again");
    let fin = rig.finished(&again);
    assert_eq!(fin.output.head, "fits now\n");
}

#[test]
fn the_in_progress_limit_follows_the_limits_it_was_built_with() {
    let rig = Rig::with_limits(RunLimits {
        per_focus: 1,
        ..quick_limits()
    });
    rig.start_ok("sleep 600");
    let refusal = rig.start(TAG, "echo no").expect_err("refused");
    assert_eq!(
        refusal.detail(),
        "1 commands are already running in this focus"
    );
}

// ── R1-10 and the refusal order ──────────────────────────────────────────────

#[test]
fn a_command_that_opens_a_remote_shell_is_refused_wherever_it_is_in_the_script() {
    let rig = Rig::new();
    for script in [
        "aws ecs execute-command --cluster c --task t --interactive --command /bin/sh",
        "aws ssm start-session --target i-0123456789",
        "echo hello\naws ecs execute-command --cluster c --task t --interactive --command bash",
        "cd /tmp\nls\naws ssm start-session --target i-0123456789",
    ] {
        let refusal = rig
            .start(TAG, script)
            .expect_err(&format!("{script:?} must be refused"));
        assert_eq!(refusal.code(), "remote_shell_command", "{script:?}");
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.invocation_count(), 0, "nothing started");
    assert!(rig.mgr.snapshot().is_empty());
}

#[test]
fn an_ordinary_command_that_merely_mentions_aws_is_not_a_remote_shell() {
    let mut rig = Rig::new();
    let fin = rig.run("echo aws ecs list-clusters is fine to mention");
    assert_eq!(fin.outcome, RunOutcome::Exit);
}

#[test]
fn a_script_that_only_searches_for_the_marker_words_is_started() {
    // G1 pin (b): one pipeline of read-only programs with literal words.
    let mut rig = Rig::new();
    let script = r#"grep -n 'ssm\|session-manager\|bastion\|start-session\|execute-command' /tmp/none 2>/dev/null | head -12 | cut -c1-200"#;
    let fin = rig.run(script);
    assert_eq!(fin.outcome, RunOutcome::Exit);
}

#[test]
fn a_script_that_mentions_the_marker_words_beside_a_second_command_is_refused() {
    // To mention a trigger word, run one command at a time.
    let rig = Rig::new();
    let script = [
        "cd /tmp; ls /tmp 2>/dev/null | head",
        r#"grep -n 'ssm\|start-session' /tmp/none 2>/dev/null | head -12; date"#,
    ]
    .join("\n");
    let refusal = rig
        .start(TAG, &script)
        .expect_err("a second command beside a marker is refused");
    assert_eq!(refusal.code(), "remote_shell_command");
    assert_eq!(rig.invocation_count(), 0, "nothing started");
}

#[test]
fn a_decoder_feeding_a_shell_is_refused_even_without_a_visible_marker() {
    let rig = Rig::new();
    for script in [
        "echo ZWNobyBoaQ== | base64 -d | sh",
        "echo hi\necho ZWNobyBoaQ== | base64 -d | bash",
    ] {
        let refusal = rig
            .start(TAG, script)
            .expect_err(&format!("{script:?} must be refused"));
        assert_eq!(refusal.code(), "remote_shell_command", "{script:?}");
    }
    assert_eq!(rig.invocation_count(), 0, "nothing started");
}

#[test]
fn a_start_is_checked_in_the_documented_order() {
    let rig = Rig::new();
    let long_remote = format!("aws ssm start-session --target i-1\n{}", "#".repeat(70_000));
    let code = |conn: &str, focus_known: bool, cwd: Option<&str>, script: &str, tag: &str| {
        let mut req = rig.request(tag, script);
        req.cwd = cwd.map(str::to_string);
        rig.mgr
            .start(&cap(), conn, focus_known, req)
            .expect_err("refused")
            .code()
    };
    // Each request breaks that rule and every later one.
    assert_eq!(
        code("not-attached", false, Some("relative"), "  ", TAG),
        "run_command_forbidden"
    );
    assert_eq!(
        code(CONN, false, Some("relative"), "  ", TAG),
        "unknown_focus"
    );
    assert_eq!(
        code(CONN, true, Some("relative/dir"), "  ", TAG),
        "invalid_working_directory"
    );
    assert_eq!(code(CONN, true, None, " \n\t ", TAG), "empty_command");
    assert_eq!(
        code(CONN, true, None, &long_remote, TAG),
        "command_too_long"
    );
    assert_eq!(
        code(CONN, true, None, "aws ssm start-session --target i-1", TAG),
        "remote_shell_command"
    );
    // A full focus: the remote-shell rule outranks the limit, the limit
    // outranks nothing a valid request can still break.
    for _ in 0..3 {
        rig.start_ok("sleep 600");
    }
    assert_eq!(
        code(CONN, true, None, "aws ssm start-session --target i-1", TAG),
        "remote_shell_command"
    );
    assert_eq!(code(CONN, true, None, "echo hi", TAG), "run_limit_reached");
}

#[test]
fn a_working_directory_must_be_an_existing_absolute_directory() {
    let rig = Rig::new();
    let file = rig.file("a-file");
    fs::write(&file, "x").unwrap();
    for bad in [
        "relative/path".to_string(),
        "./here".to_string(),
        rig.work.join("nope").display().to_string(),
        file.display().to_string(),
        String::new(),
    ] {
        let mut req = rig.request(TAG, "echo hi");
        req.cwd = Some(bad.clone());
        let refusal = rig
            .mgr
            .start(&cap(), CONN, true, req)
            .expect_err(&format!("{bad:?} must be refused"));
        assert_eq!(refusal.code(), "invalid_working_directory", "{bad:?}");
    }
    assert_eq!(rig.invocation_count(), 0);
}

#[test]
fn a_script_over_64_kib_is_refused_and_one_of_exactly_64_kib_is_run() {
    let mut rig = Rig::new();
    let limit = rig.mgr.limits().max_script_bytes;
    assert_eq!(limit, 64 * 1024);
    let too_long = format!("echo hi\n{}", "#".repeat(limit));
    assert_eq!(
        rig.start(TAG, &too_long).expect_err("refused").code(),
        "command_too_long"
    );
    let mut exact = String::from("echo exact\n");
    exact.push_str(&"#".repeat(limit - exact.len()));
    assert_eq!(exact.len(), limit);
    let fin = rig.run(&exact);
    assert_eq!(fin.output.head, "exact\n");
}

#[test]
fn a_whitespace_only_command_is_an_empty_command() {
    let rig = Rig::new();
    for script in ["", " ", "\n\n", " \t\r\n "] {
        assert_eq!(
            rig.start(TAG, script).expect_err("refused").code(),
            "empty_command",
            "{script:?}"
        );
    }
}

#[test]
fn a_connection_that_never_declared_run_command_ui_cannot_start() {
    let rig = Rig::new();
    let refusal = rig
        .mgr
        .start(
            &cap(),
            "some-other-connection",
            true,
            rig.request(TAG, "echo hi"),
        )
        .expect_err("refused");
    assert_eq!(refusal.code(), "run_command_forbidden");
    assert_eq!(rig.invocation_count(), 0);
    assert!(rig.mgr.snapshot().is_empty());
    // And one that went away may not either.
    rig.mgr.detach_conn(CONN);
    let refusal = rig
        .start(TAG, "echo hi")
        .expect_err("a detached connection is refused");
    assert_eq!(refusal.code(), "run_command_forbidden");
}

#[test]
fn the_refusal_codes_are_the_wire_vocabulary() {
    let all = [
        (RunRefusal::Forbidden, "run_command_forbidden"),
        (RunRefusal::UnknownFocus, "unknown_focus"),
        (
            RunRefusal::InvalidWorkingDirectory,
            "invalid_working_directory",
        ),
        (RunRefusal::EmptyCommand, "empty_command"),
        (RunRefusal::CommandTooLong, "command_too_long"),
        (RunRefusal::RemoteShellCommand, "remote_shell_command"),
        (
            RunRefusal::LimitReached { per_focus: 3 },
            "run_limit_reached",
        ),
        (RunRefusal::AuditUnavailable, "run_audit_unavailable"),
        (RunRefusal::ShuttingDown, "shutting_down"),
    ];
    for (refusal, code) in all {
        assert_eq!(refusal.code(), code);
        assert!(!refusal.detail().is_empty());
    }
}

// ── R1-16: the audit trail ───────────────────────────────────────────────────

#[test]
fn with_the_audit_log_unavailable_a_start_is_refused_and_nothing_is_spawned() {
    let rig = Rig::with(Setup {
        audit_unavailable: true,
        ..Setup::default()
    });
    let refusal = rig.start(TAG, "echo hi").expect_err("refused");
    assert_eq!(refusal.code(), "run_audit_unavailable");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.invocation_count(), 0, "no process was spawned");
    assert!(rig.mgr.snapshot().is_empty(), "no run record exists");
    let mut rig = rig;
    rig.pump();
    assert!(
        !rig.log
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandStarted { .. })),
        "no started frame"
    );
}

#[test]
fn a_start_that_cannot_be_audited_does_not_use_up_a_slot() {
    let rig = Rig::new();
    for _ in 0..3 {
        rig.start_ok("sleep 600");
    }
    wait_until("three shells", || rig.invocation_count() == 3);
    // The audit directory goes away (a file takes its place): appends fail.
    let audit_dir = rig.audit_path.parent().unwrap().to_path_buf();
    fs::remove_dir_all(&audit_dir).unwrap();
    fs::write(&audit_dir, "not a directory").unwrap();
    // The limit is checked before the audit, so a full focus says so...
    assert_eq!(
        rig.start(TAG, "echo hi").expect_err("refused").code(),
        "run_limit_reached"
    );
    // ...and another focus is refused for the audit, with nothing spawned.
    let count = rig.invocation_count();
    assert_eq!(
        rig.start(OTHER_TAG, "echo hi").expect_err("refused").code(),
        "run_audit_unavailable"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.invocation_count(), count);
    assert_eq!(rig.mgr.snapshot().len(), 3);
}

#[test]
fn the_audit_records_a_digest_and_counts_never_the_script_the_directory_or_the_output() {
    let mut rig = Rig::new();
    let script = "echo SCRIPTMARK-one\necho OUTMARK-$((6*7))\necho SCRIPTMARK-three";
    let id = rig.start_ok(script);
    let fin = rig.finished(&id);
    assert!(fin.output.head.contains("OUTMARK-42"));
    let lines = rig.audit();
    let started = lines
        .iter()
        .find(|l| l["event"] == "run_started")
        .expect("run_started");
    assert_eq!(started["run_id"], id.as_str());
    assert_eq!(started["tag"], TAG);
    assert_eq!(started["gesture"], "modal");
    assert_eq!(started["source"], "typed");
    assert_eq!(started["sha256"], sha256_hex(script).as_str());
    assert_eq!(started["bytes"], script.len());
    assert_eq!(started["lines"], 3);
    let hex = started["sha256"].as_str().unwrap();
    assert_eq!(hex.len(), 64);
    assert!(
        hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
        "lowercase hex"
    );
    let finished = lines
        .iter()
        .find(|l| l["event"] == "run_finished")
        .expect("run_finished");
    assert_eq!(finished["run_id"], id.as_str());
    assert_eq!(finished["outcome"], "exit");
    assert_eq!(finished["exit_code"], 0);
    assert_eq!(finished["output_bytes"], fin.output.head.len());
    assert_eq!(finished["output_lines"], 3);
    assert!(finished["duration_ms"].is_u64());
    // Nothing of the command, where it ran or what it printed.
    let text = audit_text(&rig.audit_path);
    for secret in [
        "SCRIPTMARK",
        "OUTMARK",
        "echo ",
        &rig.work.display().to_string(),
        rig.dir.path().to_str().unwrap(),
    ] {
        assert!(
            !text.contains(secret),
            "the audit file mentions {secret:?}:\n{text}"
        );
    }
}

#[test]
fn a_run_is_audited_as_started_before_it_can_have_finished() {
    let mut rig = Rig::new();
    let id = rig.start_ok("echo quick");
    rig.finished(&id);
    let events: Vec<String> = rig
        .audit()
        .iter()
        .filter(|l| l["run_id"] == id.as_str())
        .map(|l| l["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events, ["run_started", "run_finished"]);
}

// ── R1-17: what is kept ──────────────────────────────────────────────────────

#[test]
fn only_the_newest_finished_records_of_a_focus_are_kept() {
    let mut rig = Rig::with_limits(RunLimits {
        kept_per_focus: 2,
        ..quick_limits()
    });
    let mut ids = Vec::new();
    for n in 0..5 {
        let id = rig.start_ok(&format!("echo run-{n}"));
        rig.finished(&id);
        ids.push(id);
    }
    let other = rig.start(OTHER_TAG, "echo elsewhere").unwrap();
    rig.finished(&other);
    let kept: Vec<String> = rig
        .mgr
        .snapshot()
        .into_iter()
        .filter(|r| r.tag == TAG)
        .map(|r| r.run_id)
        .collect();
    assert_eq!(
        kept,
        ids[3..],
        "the oldest are dropped, the newest two stay in order"
    );
    assert!(
        rig.mgr.snapshot().iter().any(|r| r.run_id == other),
        "another focus's record is untouched"
    );
}

#[test]
fn twenty_finished_records_are_kept_per_focus_by_default() {
    let mut rig = Rig::new();
    assert_eq!(rig.mgr.limits().kept_per_focus, 20);
    let mut ids = Vec::new();
    for _ in 0..23 {
        let id = rig.start_ok("true");
        rig.finished(&id);
        ids.push(id);
    }
    let kept: Vec<String> = rig.mgr.snapshot().into_iter().map(|r| r.run_id).collect();
    assert_eq!(kept.len(), 20);
    assert_eq!(kept, ids[3..]);
}

#[test]
fn a_running_command_is_not_trimmed_by_finished_ones() {
    let mut rig = Rig::with_limits(RunLimits {
        kept_per_focus: 1,
        ..quick_limits()
    });
    let long = rig.start_ok("sleep 600");
    for _ in 0..3 {
        let id = rig.start_ok("true");
        rig.finished(&id);
    }
    let records = rig.mgr.snapshot();
    assert!(records
        .iter()
        .any(|r| r.run_id == long && r.outcome.is_none()));
    assert_eq!(records.iter().filter(|r| r.outcome.is_some()).count(), 1);
    rig.stop(&long);
}

#[test]
fn the_last_connection_going_away_drops_every_finished_record_and_keeps_running_ones() {
    let mut rig = Rig::new();
    let done = rig.run("echo finished-long-ago");
    assert_eq!(done.outcome, RunOutcome::Exit);
    let gate = rig.file("go");
    let running = rig.start_ok(&format!(
        "echo early\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho late\nsleep 600",
        gate.display()
    ));
    let want = running.clone();
    rig.wait("the early output", |log| {
        log.iter().any(|m| matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == want && text.contains("early")))
    });

    rig.mgr.detach_conn(CONN);
    let records = rig.mgr.snapshot();
    assert_eq!(
        records.len(),
        1,
        "only the running run is kept: {records:?}"
    );
    assert_eq!(records[0].run_id, running);
    assert!(records[0].outcome.is_none());

    // The next connection is told of it, with the output so far, and then
    // hears only what comes after (no repeat of "early").
    let (tx, mut rx2) = unbounded_channel();
    rig.mgr.attach_conn("ui-2", tx);
    let snap = read_snapshot(&mut rx2);
    assert_eq!(snap.runs.len(), 1);
    let runs = snap.runs;
    assert_eq!(runs[0].run_id, running);
    assert!(runs[0].outcome.is_none());
    assert!(
        format!("{}{}", runs[0].output.head, runs[0].output.tail).contains("early"),
        "the snapshot shows the output so far: {:?}",
        runs[0].output
    );
    assert!(!runs[0].output.head.contains("late"));
    fs::write(&gate, "").unwrap();
    let mut live = String::new();
    wait_until("the late output on the new connection", || {
        while let Ok(m) = rx2.try_recv() {
            if let ServerMsg::RunCommandOutput { text, .. } = m {
                live.push_str(&text);
            }
        }
        live.contains("late")
    });
    assert!(
        !live.contains("early"),
        "output already in the snapshot was sent again: {live:?}"
    );
    // CONN is gone: the run is stopped from the connection that is attached.
    assert!(
        !rig.stop(&running),
        "a connection that is not attached cannot stop a run"
    );
    assert!(rig.mgr.stop(&cap(), "ui-2", &running));
}

#[test]
fn with_two_connections_one_going_away_drops_nothing() {
    let mut rig = Rig::new();
    let (tx, mut rx2) = unbounded_channel();
    rig.mgr.attach_conn("ui-2", tx);
    let snap = read_snapshot(&mut rx2);
    assert!(snap.runs.is_empty() && snap.failed.is_empty());
    let done = rig.run("echo kept");
    assert_eq!(done.output.head, "kept\n");
    rig.mgr.detach_conn("ui-2");
    assert_eq!(rig.mgr.snapshot().len(), 1, "another connection remains");
    rig.mgr.detach_conn(CONN);
    assert!(rig.mgr.snapshot().is_empty(), "now the last one is gone");
}

#[test]
fn a_connection_attached_late_is_sent_every_run_once_and_not_the_old_frames() {
    let mut rig = Rig::new();
    let a = rig.run("echo first");
    let b = rig.run("echo second");
    assert_eq!(a.exit_code, Some(0));
    assert_eq!(b.exit_code, Some(0));
    let (tx, mut rx2) = unbounded_channel();
    rig.mgr.attach_conn("ui-2", tx);
    let snap = read_snapshot(&mut rx2);
    assert!(
        rx2.try_recv().is_err(),
        "the snapshot is all: no old frame is replayed"
    );
    let runs = snap.runs;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].output.head, "first\n");
    assert_eq!(runs[1].output.head, "second\n");
    assert_eq!(runs[0].outcome, Some(RunOutcome::Exit));
    assert_eq!(runs[0].exit_code, Some(0));
    assert!(runs[0].duration_ms.is_some());
    assert_eq!(runs[0].script, "echo first");
    assert_eq!(runs[0].cwd, rig.work.display().to_string());
}

#[test]
fn every_attached_connection_gets_every_frame_of_a_run() {
    let mut rig = Rig::new();
    let (tx, mut rx2) = unbounded_channel();
    rig.mgr.attach_conn("ui-2", tx);
    let id = rig.start_ok("echo shared");
    rig.finished(&id);
    let mut second = Vec::new();
    wait_until("the second connection's finish", || {
        while let Ok(m) = rx2.try_recv() {
            second.push(m);
        }
        fin_of(&second, &id).is_some()
    });
    assert!(second
        .iter()
        .any(|m| matches!(m, ServerMsg::RunCommandStarted { run_id, .. } if *run_id == id)));
}

// ── R1-17: daemon shutdown ───────────────────────────────────────────────────

#[test]
fn shutdown_leaves_no_run_process_alive_even_one_that_ignores_hangups() {
    let rig = Rig::new();
    let polite = rig.file("polite.pid");
    let stubborn = rig.file("stubborn.pid");
    rig.start_ok(&format!(
        "sleep 600 &\necho $! > '{}'\nwait",
        polite.display()
    ));
    rig.start_ok(&format!(
        "trap '' HUP INT TERM\nsleep 600 &\necho $! > '{}'\nwait",
        stubborn.display()
    ));
    wait_until("both sleepers", || {
        pid_from(&polite).is_some() && pid_from(&stubborn).is_some()
    });
    let pids = [pid_from(&polite).unwrap(), pid_from(&stubborn).unwrap()];
    assert!(pids.iter().all(|p| alive(*p)));
    rig.mgr.shutdown();
    // `shutdown` returns once the shells are reaped (or after giving up 2 s
    // past the SIGKILL) and the group SIGKILL is delivered. An orphaned grandchild's SIGKILL takes effect when the kernel
    // next schedules it, which on a starved runner can be after the shell was
    // reaped: poll until it is gone, no fixed sleep (`alive` counts a zombie as gone on
    // Linux only, where `/proc` says so; elsewhere it probes with signal 0, which
    // a zombie still answers).
    let deadline = Instant::now() + Duration::from_secs(10);
    for pid in pids {
        while alive(pid) {
            assert!(
                Instant::now() < deadline,
                "process {pid} survived the shutdown"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let refusal = rig
        .start(TAG, "echo late")
        .expect_err("a stopping daemon starts nothing");
    assert_eq!(refusal.code(), "shutting_down");
}

// ── the reconnect snapshot: Begin, one frame per run, End ────────────────────

/// A second connection, attached now: what it is sent is its snapshot.
fn attach(rig: &Rig, key: &str) -> UnboundedReceiver<ServerMsg> {
    let (tx, rx) = unbounded_channel();
    rig.mgr.attach_conn(key, tx);
    rx
}

/// `echo`es `n` bytes (and a newline) of text.
fn printing(n: usize) -> String {
    format!("awk 'BEGIN {{ for (i = 0; i < {n}; i++) printf \"x\"; print \"\" }}'")
}

#[test]
fn a_daemon_with_no_runs_sends_an_empty_snapshot_begin_zero_then_end_zero() {
    let rig = Rig::new();
    let mut rx = attach(&rig, "ui-2");
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerMsg::RunCommandSnapshotBegin { runs: 0 })
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerMsg::RunCommandSnapshotEnd {
            delivered: 0,
            failed: 0
        })
    ));
    assert!(rx.try_recv().is_err(), "nothing else is sent");
}

#[test]
fn a_snapshot_lists_running_runs_first_then_finished_ones_in_start_order() {
    let mut rig = Rig::new();
    let gate = rig.file("go-a");
    let r1 = rig.start_ok("echo r1; sleep 600");
    let a = rig.start_ok(&format!(
        "while [ ! -e '{}' ]; do sleep 0.02; done; echo a",
        gate.display()
    ));
    let b = rig.start_ok("echo b");
    // B finishes before A, though A started first.
    rig.finished(&b);
    fs::write(&gate, "").unwrap();
    rig.finished(&a);
    // A running run that started after the finished ones.
    let r2 = rig.start_ok("echo r2; sleep 600");

    let mut rx = attach(&rig, "ui-2");
    let snap = read_snapshot(&mut rx);
    assert!(snap.failed.is_empty());
    let ids: Vec<&str> = snap.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(
        ids,
        [r1.as_str(), r2.as_str(), a.as_str(), b.as_str()],
        "running runs first (start order), then finished ones (start order)"
    );
    assert!(snap.runs[0].outcome.is_none() && snap.runs[1].outcome.is_none());
    assert!(snap.runs[2].outcome.is_some() && snap.runs[3].outcome.is_some());
    assert!(rx.try_recv().is_err(), "nothing is interleaved or repeated");

    // The connection that attached while they ran can stop them: the Stop in
    // its snapshot works from it.
    assert!(rig.mgr.stop(&cap(), "ui-2", &r1));
    assert!(rig.mgr.stop(&cap(), "ui-2", &r2));
    let mut seen = Vec::new();
    wait_until("both runs to finish on the new connection", || {
        while let Ok(m) = rx.try_recv() {
            seen.push(m);
        }
        fin_of(&seen, &r1).is_some() && fin_of(&seen, &r2).is_some()
    });
    assert_eq!(fin_of(&seen, &r1).unwrap().outcome, RunOutcome::Stopped);
}

#[test]
fn a_connection_that_attaches_mid_run_gets_the_snapshot_whole_then_only_live_frames_without_gap_or_repeat(
) {
    let mut rig = Rig::new();
    let id = rig.start_ok("i=1; while [ $i -le 400 ]; do echo $i; i=$((i+1)); sleep 0.005; done");
    rig.wait("some output", |log| {
        log.iter()
            .any(|m| matches!(m, ServerMsg::RunCommandOutput { text, .. } if !text.is_empty()))
    });
    let mut late = Vec::new();
    for n in 0..5 {
        std::thread::sleep(Duration::from_millis(120));
        late.push(attach(&rig, &format!("late-{n}")));
    }
    let fin = rig.finished(&id);
    assert!(
        fin.output.tail.is_empty(),
        "the whole output is in the head"
    );

    for (n, rx) in late.iter_mut().enumerate() {
        // The snapshot is the first thing and is whole.
        let snap = read_snapshot(rx);
        assert_eq!(snap.runs.len(), 1, "late-{n}");
        let from_snapshot = format!("{}{}", snap.runs[0].output.head, snap.runs[0].output.tail);
        // Everything after it is a live frame of the run, nothing but.
        let mut rest = Vec::new();
        wait_until("the run's finish on the late connection", || {
            while let Ok(m) = rx.try_recv() {
                rest.push(m);
            }
            fin_of(&rest, &id).is_some()
        });
        let mut live = String::new();
        for m in &rest {
            match m {
                ServerMsg::RunCommandOutput { run_id, text, .. } => {
                    assert_eq!(*run_id, id);
                    live.push_str(text);
                }
                ServerMsg::RunCommandFinished { .. } => {}
                other => panic!("late-{n}: a non-live frame after the snapshot's end: {other:?}"),
            }
        }
        // The finished frame carries the whole output, so the last of it may
        // not have been sent live: what the connection got before it must be
        // the start of that output, with no gap and no repeat.
        let before_finish = format!("{from_snapshot}{live}");
        assert!(
            fin.output.head.starts_with(&before_finish),
            "late-{n}: the snapshot and the live frames after it are not the start of the output, once: {before_finish:?}"
        );
        assert!(
            !from_snapshot.is_empty(),
            "late-{n}: the snapshot of a running run shows its output so far"
        );
    }
}

// ── a frame over the frame budget becomes an error naming the run ────────────

#[test]
fn a_frame_over_the_frame_budget_is_replaced_by_a_run_error_naming_the_run_and_never_dropped() {
    let budget = 12_000;
    let mut rig = Rig::with_limits(RunLimits {
        frame_budget: budget,
        ..quick_limits()
    });
    // Output far over the budget (11 KB of text), a trivial run, and a run
    // whose own script is over the budget (the `Started` frame carries it).
    let big = rig.start_ok(&printing(11_000));
    rig.finished_or_error(&big);
    let small = rig.start_ok("echo hi");
    let fin = rig.finished(&small);
    assert_eq!(
        fin.output.head, "hi\n",
        "a frame within the budget is sent as usual"
    );
    let long_script = format!(": '{}'", "z".repeat(11_900));
    let long = rig.start_ok(&long_script);
    rig.finished(&long);
    rig.pump();

    let errors = |id: &str| {
        rig.log
            .iter()
            .filter(|m| {
                matches!(m, ServerMsg::RunCommandRunError { run_id, code }
                    if run_id == id && code == "frame_too_large")
            })
            .count()
    };
    assert!(
        errors(&big) >= 1,
        "the big run's output frame became an error"
    );
    assert!(
        !rig.log
            .iter()
            .any(|m| fin_of(std::slice::from_ref(m), &big).is_some()),
        "the over-budget finished frame was sent anyway"
    );
    assert!(
        errors(&long) >= 1,
        "the started frame with the long script became an error"
    );
    assert!(
        !rig.log.iter().any(|m| matches!(
            m,
            ServerMsg::RunCommandStarted { run_id, .. } if *run_id == long
        )),
        "the over-budget started frame was sent anyway"
    );
    assert_eq!(
        errors(&small),
        0,
        "a frame within the budget is never an error"
    );
    // No run frame of any kind is over the budget once encoded.
    for m in &rig.log {
        if let Ok(v) = serde_json::to_vec(m) {
            assert!(v.len() <= budget, "a {} byte frame went out", v.len());
        }
    }

    // The snapshot is one frame per run: the two that do not fit are errors
    // naming them, the one that does is delivered, and End adds up.
    let mut rx = attach(&rig, "ui-2");
    let snap = read_snapshot(&mut rx);
    let delivered: Vec<&str> = snap.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(delivered, [small.as_str()]);
    assert_eq!(snap.failed, [big.clone(), long.clone()]);
}

impl Rig {
    /// Wait for the run's `Finished` frame, or, when the frame was too big to
    /// send, for the error that stands for it.
    fn finished_or_error(&mut self, id: &str) {
        let id = id.to_string();
        self.wait("a finished frame or its error", |log| {
            fin_of(log, &id).is_some()
                || log.iter().any(
                    |m| matches!(m, ServerMsg::RunCommandRunError { run_id, .. } if *run_id == id),
                )
        });
        // The error that stands for the finished frame comes after any error
        // for output frames: wait for the run to be a record too.
        wait_until("the run to be recorded as finished", || {
            self.mgr
                .snapshot()
                .iter()
                .any(|r| r.run_id == id && r.outcome.is_some())
        });
        self.pump();
    }
}

// ── the memory cap over every focus ──────────────────────────────────────────

/// Limits under which two runs that each hold about 2 KB fit and three do not.
fn cap_limits(total: usize) -> RunLimits {
    RunLimits {
        total_bytes: total,
        ..quick_limits()
    }
}

fn ids_on_record(rig: &Rig) -> Vec<String> {
    rig.mgr.snapshot().into_iter().map(|r| r.run_id).collect()
}

#[test]
fn over_the_total_cap_the_oldest_finished_run_of_any_focus_is_dropped_first() {
    let mut rig = Rig::with_limits(cap_limits(5_000));
    let first = rig.start(TAG, &printing(2_000)).unwrap();
    rig.finished(&first);
    let second = rig.start(OTHER_TAG, &printing(2_000)).unwrap();
    rig.finished(&second);
    assert_eq!(
        ids_on_record(&rig),
        [first.clone(), second.clone()],
        "two fit"
    );
    // A third, in the first focus again, takes the total over the cap. The
    // oldest finished run goes, though the focus holds far fewer than its
    // per-focus limit.
    let third = rig.start(TAG, &printing(2_000)).unwrap();
    rig.finished(&third);
    assert_eq!(ids_on_record(&rig), [second.clone(), third.clone()]);

    // A later snapshot does not have it either.
    let mut rx = attach(&rig, "ui-2");
    let snap = read_snapshot(&mut rx);
    let ids: Vec<String> = snap.runs.into_iter().map(|r| r.run_id).collect();
    assert_eq!(ids, [second, third]);
}

#[test]
fn the_cap_drops_by_finish_order_not_by_start_order() {
    let mut rig = Rig::with_limits(cap_limits(5_000));
    let gate = rig.file("go");
    // A starts first but finishes second; B starts second and finishes first.
    let a = rig
        .start(
            TAG,
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.02; done; {}",
                gate.display(),
                printing(2_000)
            ),
        )
        .unwrap();
    let b = rig.start(TAG, &printing(2_000)).unwrap();
    rig.finished(&b);
    fs::write(&gate, "").unwrap();
    rig.finished(&a);
    assert_eq!(ids_on_record(&rig), [a.clone(), b.clone()], "two fit");

    let c = rig.start(TAG, &printing(2_000)).unwrap();
    rig.finished(&c);
    assert_eq!(
        ids_on_record(&rig),
        [a, c],
        "B finished first, so B is the oldest finished run and goes (A started first but is newer)"
    );
}

#[test]
fn a_running_run_is_never_dropped_by_the_cap_even_when_it_alone_is_over_it() {
    let mut rig = Rig::with_limits(cap_limits(1_000));
    let running = rig.start_ok(&format!("{}; sleep 600", printing(3_000)));
    wait_until("its 3 KB of output", || {
        rig.mgr
            .snapshot()
            .iter()
            .any(|r| r.run_id == running && r.output.head.len() >= 3_000)
    });
    // It holds more than the cap and is still here, running.
    let held: usize = rig.mgr.snapshot().iter().map(|r| r.output.head.len()).sum();
    assert!(held > 1_000);
    assert_eq!(ids_on_record(&rig), std::slice::from_ref(&running));

    // A finished run is not exempt: the one that finishes while the total is
    // over the cap goes at once, the running one stays.
    let short = rig.run("echo small");
    assert_eq!(short.outcome, RunOutcome::Exit);
    let records = rig.mgr.snapshot();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].run_id, running);
    assert!(records[0].outcome.is_none(), "still running");

    // Once it finishes it is just another finished run, over the cap.
    assert!(rig.stop(&running));
    rig.finished(&running);
    assert!(rig.mgr.snapshot().is_empty());
}

#[test]
fn a_run_that_starts_over_the_cap_pushes_out_the_oldest_finished_run() {
    let mut rig = Rig::with_limits(cap_limits(5_000));
    let done = rig.start(TAG, &printing(2_000)).unwrap();
    rig.finished(&done);
    assert_eq!(
        ids_on_record(&rig),
        std::slice::from_ref(&done),
        "it fits alone"
    );
    // The new run's script alone (8 KB) is over the cap: eviction is on the
    // start, before anything has finished.
    let big_script = format!("# {}\nsleep 600", "z".repeat(8_000));
    let next = rig.start(OTHER_TAG, &big_script).unwrap();
    assert_eq!(
        ids_on_record(&rig),
        std::slice::from_ref(&next),
        "the finished run was dropped as the new one started"
    );
    assert!(rig.stop(&next));
}

// ── Stop is for a connection that attached (declared run_command_ui) ─────────

#[test]
fn a_stop_from_a_connection_that_never_attached_does_nothing() {
    let rig = Rig::new();
    let id = rig.start_ok("sleep 600");
    assert!(!rig.mgr.stop(&cap(), "never-attached", &id));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.running(), 1, "the run keeps running");
    assert!(rig.stop(&id), "the attached connection can stop it");
}

// ── the remote-shell refusal is a reminder, and says so ──────────────────────

/// `aws ecs execute-command` over two lines, built from pieces so this file
/// never holds the whole command on one line.
fn split_ecs_command() -> String {
    let (service, verb) = ("aws ecs", "execute");
    format!("{service} \\\n{verb}-command --cluster c --task t --interactive --command /bin/sh")
}

fn split_ssm_command() -> String {
    let (service, verb) = ("aws ssm", "start");
    format!("echo before\n{service} \\\n  {verb}-session --target i-0123456789")
}

#[test]
fn a_matched_command_split_over_two_lines_by_a_backslash_continuation_is_refused() {
    let rig = Rig::new();
    for script in [split_ecs_command(), split_ssm_command()] {
        let refusal = rig
            .start(TAG, &script)
            .expect_err(&format!("{script:?} must be refused"));
        assert_eq!(refusal.code(), "remote_shell_command", "{script:?}");
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.invocation_count(), 0, "nothing started");
    assert!(rig.mgr.snapshot().is_empty());
}

#[test]
fn the_remote_shell_refusal_says_it_is_a_reminder_and_not_a_security_control() {
    let rig = Rig::new();
    let refusal = rig.start(TAG, &split_ecs_command()).unwrap_err();
    let detail = refusal.detail().to_lowercase();
    assert!(detail.contains("reminder"), "{detail}");
    assert!(detail.contains("not a security control"), "{detail}");
}

#[test]
fn ssh_and_docker_exec_are_not_refused_the_check_is_a_guard_rail_not_a_filter() {
    let mut rig = Rig::new();
    // Defined as functions so that nothing leaves the machine; the lines are
    // the commands a person would type.
    let fin = rig.run(
        "ssh() { echo \"would ssh $*\"; }\nssh prod-host\ndocker() { echo \"would docker $*\"; }\ndocker exec -it web sh",
    );
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(
        fin.output.head,
        "would ssh prod-host\nwould docker exec -it web sh\n"
    );
}

// ── the audit's books after a crash ──────────────────────────────────────────

use crate::terminal::audit::{RefusalChannel, RunAuditOutcome};

fn started_line(id: &str, tag: &str) -> crate::terminal::audit::AuditEvent {
    crate::terminal::audit::AuditEvent::RunStarted {
        run_id: id.into(),
        tag: tag.into(),
        gesture: RunGesture::Modal,
        source: RunSource::Typed,
        sha256: "ab".repeat(32),
        bytes: 10,
        lines: 1,
        offer_id: None,
        edited_from_offer: None,
    }
}

fn finished_line(id: &str, tag: &str) -> crate::terminal::audit::AuditEvent {
    crate::terminal::audit::AuditEvent::RunFinished {
        run_id: id.into(),
        tag: tag.into(),
        outcome: RunAuditOutcome::Exit,
        exit_code: Some(0),
        duration_ms: 5,
        output_bytes: 3,
        output_lines: 1,
    }
}

/// A fresh audit file in a temp dir.
fn audit_in(dir: &TempDir) -> (AuditLog, PathBuf) {
    let path = fs::canonicalize(dir.path())
        .unwrap()
        .join("audit")
        .join("terminal.jsonl");
    (AuditLog::open(&path).expect("open the audit log"), path)
}

fn events_of(path: &Path, id: &str) -> Vec<Value> {
    audit_lines(path)
        .into_iter()
        .filter(|l| l["run_id"] == id)
        .collect()
}

#[test]
fn a_run_started_with_no_run_finished_is_closed_once_as_daemon_restarted_with_zero_counts() {
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    audit.append(&started_line("lost-1", "focus-x")).unwrap();
    audit.append(&started_line("done-1", "focus-y")).unwrap();
    audit.append(&finished_line("done-1", "focus-y")).unwrap();

    assert_eq!(super::close_unfinished_runs(&audit), 1);

    let lost = events_of(&path, "lost-1");
    assert_eq!(lost.len(), 2, "started, then the closing line: {lost:#?}");
    let closing = &lost[1];
    assert_eq!(closing["event"], "run_finished");
    assert_eq!(closing["outcome"], "daemon_restarted");
    assert_eq!(closing["tag"], "focus-x", "the same tag as the start");
    assert_eq!(closing["run_id"], "lost-1");
    assert!(closing["exit_code"].is_null());
    assert_eq!(closing["duration_ms"], 0);
    assert_eq!(closing["output_bytes"], 0);
    assert_eq!(closing["output_lines"], 0);
    assert!(
        closing["ts"].is_string(),
        "it is a line like any other: {closing}"
    );
}

#[test]
fn closing_the_unfinished_runs_twice_closes_nothing_the_second_time() {
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    audit.append(&started_line("lost-1", "t")).unwrap();
    audit.append(&started_line("lost-2", "t")).unwrap();
    assert_eq!(super::close_unfinished_runs(&audit), 2);
    let after_first = fs::read_to_string(&path).unwrap();
    assert_eq!(super::close_unfinished_runs(&audit), 0);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        after_first,
        "the second call appended nothing"
    );
}

#[test]
fn runs_that_finished_are_left_alone_by_the_close() {
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    for id in ["a", "b"] {
        audit.append(&started_line(id, "t")).unwrap();
        audit.append(&finished_line(id, "t")).unwrap();
    }
    let before = fs::read_to_string(&path).unwrap();
    assert_eq!(super::close_unfinished_runs(&audit), 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn a_run_started_in_the_newest_rotated_audit_file_is_closed_too() {
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    let audit = audit.with_rotation(1_500, 3);
    audit.append(&started_line("lost-rotated", "t")).unwrap();
    // A line bigger than the rotation threshold: the file with the start in
    // it is moved aside.
    audit
        .append(&crate::terminal::audit::AuditEvent::RunRefused {
            tag: Some("p".repeat(2_000)),
            code: "padding".into(),
            gesture: None,
            channel: RefusalChannel::Ipc,
            peer_pid: None,
            peer_exe: None,
        })
        .unwrap();
    assert_eq!(
        audit.recent_files().len(),
        2,
        "one rotated file and the live one"
    );
    assert!(
        !fs::read_to_string(&path).unwrap().contains("lost-rotated"),
        "the start is in the rotated file, not the live one"
    );

    assert_eq!(super::close_unfinished_runs(&audit), 1);
    let events = events_of(&path, "lost-rotated");
    assert_eq!(events.len(), 2, "{events:#?}");
    assert_eq!(events[1]["outcome"], "daemon_restarted");
}

#[test]
fn the_close_reads_only_run_ids_and_tags_and_skips_lines_it_cannot_read() {
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    // A start line as another version might have written it, with more in it
    // than ids and a tag; lines that are not JSON; a start with no id.
    let hand_written = [
        r#"{"ts":"2026-01-01T00:00:00.000Z","event":"run_started","run_id":"hand-1","tag":"focus-h","script":"SECRETSCRIPT-1","cwd":"/secret/dir","sha256":"cafebabe","bytes":9,"lines":1}"#,
        "this is not json at all",
        r#"{"ts":"2026-01-01T00:00:00.000Z","event":"run_started","tag":"no-id"}"#,
        r#"{"ts":"2026-01-01T00:00:00.000Z","event":"run_started","run_id":"hand-2"}"#,
        r#"{"event":"run_started","run_id":42,"tag":"numeric-id"}"#,
        r#"{"ts":"2026-01-01T00:00:00.000Z","event":"refused","run_id":"hand-3","tag":"not-a-run"}"#,
    ];
    fs::write(&path, hand_written.join("\n") + "\n").unwrap();

    assert_eq!(super::close_unfinished_runs(&audit), 2, "hand-1 and hand-2");
    let closing_h1 = events_of(&path, "hand-1").pop().unwrap();
    assert_eq!(closing_h1["outcome"], "daemon_restarted");
    assert_eq!(closing_h1["tag"], "focus-h");
    let closing_h2 = events_of(&path, "hand-2").pop().unwrap();
    assert_eq!(
        closing_h2["tag"], "",
        "a start without a tag closes with an empty one"
    );
    let text = fs::read_to_string(&path).unwrap();
    let appended = text
        .lines()
        .skip(hand_written.len())
        .collect::<Vec<_>>()
        .join("\n");
    for secret in ["SECRETSCRIPT-1", "/secret/dir", "cafebabe"] {
        assert!(
            !appended.contains(secret),
            "the closing lines carry {secret}: {appended}"
        );
    }
}

#[test]
fn a_log_that_records_nothing_has_nothing_to_close() {
    assert_eq!(super::close_unfinished_runs(&AuditLog::disabled()), 0);
    assert_eq!(super::close_unfinished_runs(&AuditLog::unavailable()), 0);
}

#[test]
fn reconciling_at_daemon_start_closes_the_runs_the_last_daemon_left_open() {
    use crate::terminal::{TerminalConfig, TerminalManager};
    let dir = TempDir::new().unwrap();
    let (audit, path) = audit_in(&dir);
    audit.append(&started_line("crashed-1", "focus-c")).unwrap();
    audit.append(&started_line("fine-1", "focus-c")).unwrap();
    audit.append(&finished_line("fine-1", "focus-c")).unwrap();

    let mgr = TerminalManager::new(TerminalConfig {
        audit: audit.clone(),
        ..TerminalConfig::in_memory()
    });
    assert_eq!(
        events_of(&path, "crashed-1").len(),
        1,
        "building the manager does not touch the audit's books"
    );
    mgr.lock().unwrap().reconcile();

    let crashed = events_of(&path, "crashed-1");
    assert_eq!(crashed.len(), 2, "{crashed:#?}");
    assert_eq!(crashed[1]["event"], "run_finished");
    assert_eq!(crashed[1]["outcome"], "daemon_restarted");
    assert_eq!(crashed[1]["tag"], "focus-c");
    assert_eq!(
        events_of(&path, "fine-1").len(),
        2,
        "a finished run is left alone"
    );

    // Another start finds nothing more to close.
    mgr.lock().unwrap().reconcile();
    assert_eq!(events_of(&path, "crashed-1").len(), 2);
}

// ── the orphan ledger: a run is in it from its spawn until its shell is reaped ─
//
// What the next daemon does with a leftover record is `tests/run_orphan_sweep.rs`;
// here only what the running daemon writes, and when it stops writing it.

/// How long a record may take to leave the ledger once its run has ended.
const LEDGER_WAIT: Duration = Duration::from_secs(8);

/// Turn the ledger on for `rig`'s runs; the file it will write.
fn ledger_for(rig: &Rig) -> PathBuf {
    let path = rig.file("ledger").join("run-processes.json");
    rig.mgr.set_ledger(Arc::new(ChildLedger::new(path.clone())));
    path
}

/// The records in the ledger file (none when there is no file).
fn ledgered(path: &Path) -> Vec<ChildRecord> {
    read_ledger_file(path)
        .map(|f| f.children)
        .unwrap_or_default()
}

fn wait_ledger_empty(path: &Path) {
    let end = Instant::now() + LEDGER_WAIT;
    while !ledgered(path).is_empty() {
        assert!(
            Instant::now() < end,
            "the run's record never left the ledger: {:?}",
            ledgered(path)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The ledger holds exactly one record, and it is the run whose shell is
/// `shell`: its own group, marked as a run.
fn assert_ledgered_as_the_only_run(path: &Path, shell: u32) {
    let file = read_ledger_file(path).expect("the ledger file exists and reads");
    assert_eq!(file.daemon_pid, std::process::id(), "it names this daemon");
    assert_eq!(file.children.len(), 1, "{:?}", file.children);
    let rec = &file.children[0];
    assert_eq!(rec.pid, shell, "the record is the shell's pid");
    assert_eq!(rec.pgid, shell, "the shell leads its own group");
    assert!(rec.run, "the record says it is a run");
}

/// A script that tells its shell's pid, then waits until `gate` exists.
fn gated(pidfile: &Path, gate: &Path) -> String {
    format!(
        "echo $$ > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done",
        pidfile.display(),
        gate.display()
    )
}

/// A script that tells its shell's pid, then sleeps for ten minutes.
fn sleeping(pidfile: &Path) -> String {
    format!("echo $$ > '{}'\nsleep 600", pidfile.display())
}

fn shell_pid(pidfile: &Path) -> u32 {
    wait_until("the shell to say its pid", || pid_from(pidfile).is_some());
    pid_from(pidfile).unwrap() as u32
}

#[test]
fn a_run_is_in_the_ledger_as_soon_as_it_has_started_and_leaves_it_when_it_exits_on_its_own() {
    let mut rig = Rig::new();
    let ledger = ledger_for(&rig);
    let (pidfile, gate) = (rig.file("shell.pid"), rig.file("gate"));
    let id = rig.start_ok(&gated(&pidfile, &gate));
    // No waiting: a started run is already recorded.
    let shell = shell_pid(&pidfile);
    assert_ledgered_as_the_only_run(&ledger, shell);
    assert!(alive(shell as i32), "it is a live process while recorded");

    fs::write(&gate, "").unwrap();
    assert_eq!(rig.finished(&id).outcome, RunOutcome::Exit);
    wait_ledger_empty(&ledger);
}

#[test]
fn a_run_that_is_stopped_is_in_the_ledger_until_it_is_gone() {
    let mut rig = Rig::new();
    let ledger = ledger_for(&rig);
    let pidfile = rig.file("shell.pid");
    let id = rig.start_ok(&sleeping(&pidfile));
    let shell = shell_pid(&pidfile);
    assert_ledgered_as_the_only_run(&ledger, shell);

    assert!(rig.stop(&id));
    assert_eq!(rig.finished(&id).outcome, RunOutcome::Stopped);
    wait_ledger_empty(&ledger);
    wait_until("the shell to be gone", || !alive(shell as i32));
}

#[test]
fn a_run_that_times_out_is_in_the_ledger_until_it_is_gone() {
    let mut rig = Rig::with_limits(RunLimits {
        timeout: Duration::from_secs(3),
        ..quick_limits()
    });
    let ledger = ledger_for(&rig);
    let pidfile = rig.file("shell.pid");
    let id = rig.start_ok(&sleeping(&pidfile));
    let shell = shell_pid(&pidfile);
    assert_ledgered_as_the_only_run(&ledger, shell);

    assert_eq!(rig.finished(&id).outcome, RunOutcome::TimedOut);
    wait_ledger_empty(&ledger);
    wait_until("the shell to be gone", || !alive(shell as i32));
}

#[test]
fn a_clean_shutdown_that_ended_every_run_leaves_no_ledger_file_even_for_a_run_that_ignores_hangups()
{
    let rig = Rig::new();
    let ledger = ledger_for(&rig);
    let (polite, stubborn) = (rig.file("polite.pid"), rig.file("stubborn.pid"));
    rig.start_ok(&sleeping(&polite));
    rig.start_ok(&format!(
        "echo $$ > '{}'\ntrap '' HUP INT TERM\nsleep 600 &\nwait",
        stubborn.display()
    ));
    let (polite, stubborn) = (shell_pid(&polite), shell_pid(&stubborn));
    let recorded: Vec<u32> = ledgered(&ledger).iter().map(|r| r.pid).collect();
    assert!(
        recorded.contains(&polite) && recorded.contains(&stubborn) && recorded.len() == 2,
        "both runs are recorded while running: {recorded:?}"
    );

    rig.mgr.shutdown();

    assert!(
        !ledger.exists(),
        "every shell was reaped, so nothing is left for a next start to sweep: {:?}",
        ledgered(&ledger)
    );
    wait_until("both shells to be gone", || {
        !alive(polite as i32) && !alive(stubborn as i32)
    });
}

#[test]
fn a_run_that_ends_leaves_the_record_of_a_run_that_is_still_going() {
    let mut rig = Rig::new();
    let ledger = ledger_for(&rig);
    let (first_pid, second_pid) = (rig.file("first.pid"), rig.file("second.pid"));
    let first = rig.start_ok(&sleeping(&first_pid));
    rig.start_ok(&sleeping(&second_pid));
    let (first_shell, second_shell) = (shell_pid(&first_pid), shell_pid(&second_pid));
    assert_eq!(ledgered(&ledger).len(), 2);

    assert!(rig.stop(&first));
    rig.finished(&first);
    let end = Instant::now() + LEDGER_WAIT;
    while ledgered(&ledger).iter().any(|r| r.pid == first_shell) {
        assert!(Instant::now() < end, "the stopped run's record stayed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let left = ledgered(&ledger);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].pid, second_shell);
    assert!(alive(second_shell as i32));
}

#[test]
fn a_start_that_is_refused_leaves_no_record() {
    let rig = Rig::with(Setup {
        audit_unavailable: true,
        ..Setup::default()
    });
    let ledger = ledger_for(&rig);
    let refusal = rig.start(TAG, "sleep 600").expect_err("refused");
    assert_eq!(refusal.code(), "run_audit_unavailable");
    let empty = rig.start(TAG, "  ").expect_err("refused");
    assert_eq!(empty.code(), "empty_command");
    assert!(ledgered(&ledger).is_empty(), "{:?}", ledgered(&ledger));
}

#[test]
fn a_run_that_could_not_start_leaves_no_record() {
    let mut rig = Rig::with(Setup {
        shell: Some(PathBuf::from("/nonexistent/no-such-shell")),
        ..Setup::default()
    });
    let ledger = ledger_for(&rig);
    let id = rig.start_ok("sleep 600");
    assert_eq!(rig.finished(&id).outcome, RunOutcome::CouldNotStart);
    assert!(ledgered(&ledger).is_empty(), "{:?}", ledgered(&ledger));
}

// ── what the ledger and the logs may never hold ──────────────────────────────

fn contains_bytes(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[test]
fn nothing_of_the_command_its_directory_or_its_output_reaches_the_ledger_or_the_logs() {
    let (logs, _capture) = crate::test_log::capture_logs();
    let mut rig = Rig::new();
    let ledger = ledger_for(&rig);
    let marker = format!("CANARY{}", uuid::Uuid::new_v4().simple());
    let cwd = rig.work.join(format!("dir-{marker}"));
    fs::create_dir_all(&cwd).unwrap();
    let script = format!("echo OUT-{marker}\n: script-{marker}\nsleep 600");
    let mut req = rig.request(TAG, &script);
    req.cwd = Some(cwd.display().to_string());
    let id = rig
        .mgr
        .start(&cap(), CONN, true, req)
        .unwrap_or_else(|r| panic!("refused: {}", r.code()));
    let printed = format!("OUT-{marker}");
    rig.wait("the run's output", |log| {
        log.iter().any(|m| {
            matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. }
                if *run_id == id && text.contains(&printed))
        })
    });

    // While it runs: the file holds the run, and no canary is anywhere in the
    // ledger's directory (the file, its lock, a temp file).
    assert_eq!(ledgered(&ledger).len(), 1, "the run is recorded");
    let dir = ledger.parent().unwrap();
    let scan = |when: &str| {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let bytes = fs::read(entry.path()).unwrap_or_default();
            for secret in [marker.as_str(), script.as_str(), &cwd.display().to_string()] {
                assert!(
                    !contains_bytes(&bytes, secret),
                    "{when}: {} holds {secret:?}",
                    entry.path().display()
                );
            }
        }
    };
    scan("while it ran");

    assert!(rig.stop(&id));
    rig.finished(&id);
    scan("after it ended");

    let everything = format!(
        "{}\n{}",
        logs.text(),
        crate::test_log::global_lines().join("\n")
    );
    assert!(
        !everything.contains(&marker),
        "the logs name the command, its directory or its output"
    );
}

// ── shutdown through the shared handle ───────────────────────────────────────

#[test]
fn a_panic_elsewhere_that_poisoned_the_terminal_manager_does_not_keep_shutdown_from_ending_runs() {
    use crate::terminal::store::TerminalStore;
    use crate::terminal::{TerminalConfig, TerminalManager};

    let rig = Rig::new(); // only for its fake shell and working directory
    let terminals = TerminalManager::new(TerminalConfig {
        audit: AuditLog::open(&rig.file("terminals-audit").join("terminal.jsonl"))
            .expect("open the audit log"),
        store: TerminalStore::in_memory(),
        pane_registry: None,
    });
    // Whatever happens below, no run outlives this test.
    struct EndRuns(Arc<Mutex<TerminalManager>>);
    impl Drop for EndRuns {
        fn drop(&mut self) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
        }
    }
    let _end_runs = EndRuns(Arc::clone(&terminals));
    let ledger = rig.file("terminals-ledger").join("run-processes.json");
    let (shell_file, sleeper_file) = (rig.file("shell.pid"), rig.file("sleeper.pid"));
    let (tx, _rx) = unbounded_channel();
    {
        let mut tm = terminals.lock().unwrap();
        tm.configure_runs_for_test(quick_limits(), rig.file("login-shell"));
        tm.set_run_ledger(Arc::new(ChildLedger::new(ledger.clone())));
        tm.runs().attach_conn(CONN, tx);
        let script = format!(
            "echo $$ > '{}'\nsleep 600 &\necho $! > '{}'\nwait",
            shell_file.display(),
            sleeper_file.display()
        );
        tm.runs()
            .start(&cap(), CONN, true, rig.request(TAG, &script))
            .unwrap_or_else(|r| panic!("refused: {}", r.code()));
    }
    let shell = shell_pid(&shell_file);
    let sleeper = shell_pid(&sleeper_file);
    assert!(alive(shell as i32) && alive(sleeper as i32));
    assert_eq!(ledgered(&ledger).len(), 1);

    // A thread panics while it holds the manager's lock.
    let holder = Arc::clone(&terminals);
    let died = std::thread::spawn(move || {
        let _held = holder.lock().unwrap();
        panic!("poisoning the terminal manager's lock on purpose");
    })
    .join();
    assert!(died.is_err());
    assert!(terminals.is_poisoned(), "setup: the lock is poisoned");

    TerminalManager::shutdown_shared(&terminals);

    wait_until(
        "the run's shell and its background child to be gone",
        || !alive(shell as i32) && !alive(sleeper as i32),
    );
    assert!(!ledger.exists(), "{:?}", ledgered(&ledger));
}
