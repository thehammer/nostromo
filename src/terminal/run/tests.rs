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
use crate::ipc::orphans::Target;
use crate::ipc::protocol::{RunGesture, RunOutcome, RunOutputWire, RunSource, ServerMsg};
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
        self.mgr.stop(&cap(), id)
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
                ServerMsg::RunCommandSnapshot { .. } => "snapshot",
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
    // The audit holds the true counts of the raw output.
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
    assert_eq!(finished["output_bytes"], 2_000_000);
    assert_eq!(finished["output_lines"], 1);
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
    let first = rx2.try_recv().expect("a snapshot arrives as it attaches");
    match first {
        ServerMsg::RunCommandSnapshot { runs } => {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].run_id, running);
            assert!(runs[0].outcome.is_none());
            assert!(
                format!("{}{}", runs[0].output.head, runs[0].output.tail).contains("early"),
                "the snapshot shows the output so far: {:?}",
                runs[0].output
            );
            assert!(!runs[0].output.head.contains("late"));
        }
        other => panic!("expected a snapshot first, got {other:?}"),
    }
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
    assert!(rig.stop(&running));
}

#[test]
fn with_two_connections_one_going_away_drops_nothing() {
    let mut rig = Rig::new();
    let (tx, mut rx2) = unbounded_channel();
    rig.mgr.attach_conn("ui-2", tx);
    assert!(matches!(
        rx2.try_recv(),
        Ok(ServerMsg::RunCommandSnapshot { runs }) if runs.is_empty()
    ));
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
    let mut frames = Vec::new();
    while let Ok(m) = rx2.try_recv() {
        frames.push(m);
    }
    assert_eq!(
        frames.len(),
        1,
        "one snapshot and nothing replayed: {frames:?}"
    );
    match &frames[0] {
        ServerMsg::RunCommandSnapshot { runs } => {
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0].output.head, "first\n");
            assert_eq!(runs[1].output.head, "second\n");
            assert_eq!(runs[0].outcome, Some(RunOutcome::Exit));
            assert_eq!(runs[0].exit_code, Some(0));
            assert!(runs[0].duration_ms.is_some());
            assert_eq!(runs[0].script, "echo first");
            assert_eq!(runs[0].cwd, rig.work.display().to_string());
        }
        other => panic!("expected a snapshot, got {other:?}"),
    }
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
    for pid in pids {
        assert!(!alive(pid), "process {pid} survived the shutdown");
    }
    let refusal = rig
        .start(TAG, "echo late")
        .expect_err("a stopping daemon starts nothing");
    assert_eq!(refusal.code(), "shutting_down");
}
