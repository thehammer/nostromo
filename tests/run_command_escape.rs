//! Run Command: a command that leaves the process group does not pin the
//! runner.
//!
//! Stop, the timeout and shutdown reach the shell and its process group. A
//! command that moves something out of it (`set -m; cmd &` under a shell that
//! can, `setsid`) leaves a process holding the output pipe after the shell is
//! gone. The runner reads the pipe until the shell has been reaped and a short
//! drain wait has passed, then lets go of its end: such a process costs no
//! reader thread and no descriptor, and the run is not held until it exits.
//!
//! One `#[test]` in its own file, so this process has no other test to move
//! its descriptor count.

use std::path::Path;
use std::time::{Duration, Instant};

#[path = "support/run_rig.rs"]
mod rig;
use rig::*;

/// How long each escaped process lives: much longer than any wait below.
const SLEEPER_SECS: u32 = 6;
/// The drain wait (1 s) and a generous margin.
const FINISHED_WITHIN: Duration = Duration::from_millis(3_500);
const READER_GONE_WITHIN: Duration = Duration::from_secs(2);
const RUNS: usize = 25;

fn open_fds() -> usize {
    ["/proc/self/fd", "/dev/fd"]
        .iter()
        .find_map(|dir| std::fs::read_dir(dir).ok())
        .expect("a directory listing this process's descriptors")
        .count()
}

/// Backgrounds a process that has left the shell's process group (and keeps
/// the output pipe it inherited), records its pid, and prints `done`. The shell
/// waits until the process has really left the group: one still in it when the
/// shell is reaped is killed with the rest of the group, which is what this
/// test is not about.
fn escaping_script(pid_file: &Path) -> String {
    format!(
        "if command -v setsid >/dev/null 2>&1; then\n\
           setsid sleep {SLEEPER_SECS} &\n\
         else\n\
           set -m\n\
           sleep {SLEEPER_SECS} &\n\
         fi\n\
         pid=$!\n\
         echo $pid > '{}'\n\
         for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do\n\
           [ \"$(ps -o pgid= -p $pid | tr -d ' ')\" != \"$(ps -o pgid= -p $$ | tr -d ' ')\" ] && break\n\
           sleep 0.05\n\
         done\n\
         echo done\n",
        pid_file.display()
    )
}

async fn within(limit: Duration, what: &str, mut cond: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < limit, "{what} (not within {limit:?})");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    start.elapsed()
}

#[tokio::test]
async fn a_command_that_leaves_the_process_group_costs_no_reader_no_descriptor_and_no_wait() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let readers = || d.terminals.lock().unwrap().runs().open_readers();

    // Warm up: descriptors a first run opens once (the audit file, threads).
    for _ in 0..2 {
        let (_, fin) = app.run("echo warm", Some(&d.work)).await;
        assert_eq!(fin.output.head, "warm\n");
    }
    within(READER_GONE_WITHIN, "the warm-up readers to end", || {
        readers() == 0
    })
    .await;
    let baseline = open_fds();

    let mut sleepers = Vec::new();
    for n in 0..RUNS {
        let pid_file = d.file(&format!("sleeper-{n}.pid"));
        let began = Instant::now();
        let req = app
            .start(TAG, &escaping_script(&pid_file), Some(&d.work))
            .await;
        let id = app.started(&req).await;
        let fin = app.finished(&id).await;
        let took = began.elapsed();

        assert_eq!(
            fin.outcome,
            nostromo::ipc::protocol::RunOutcome::Exit,
            "run {n}"
        );
        assert!(
            fin.output.head.contains("done"),
            "run {n}: its output is shown: {:?}",
            fin.output
        );
        let pid = pid_from(&pid_file).unwrap_or_else(|| panic!("run {n}: no sleeper pid"));
        sleepers.push(pid);
        assert!(
            alive(pid),
            "run {n}: the background process {pid} died with the shell, so it never left the \
             group and this test proves nothing. Output: {:?}",
            fin.output
        );
        assert!(
            took < FINISHED_WITHIN,
            "run {n}: the finished frame took {took:?}: the run waited for the escaped process"
        );

        // The reader lets go of the pipe although the process still holds it.
        within(
            READER_GONE_WITHIN,
            &format!("run {n}'s reader to end"),
            || readers() == 0,
        )
        .await;
        assert!(
            alive(pid),
            "run {n}: the escaped process should still be running when the reader is gone"
        );
        let fds = open_fds();
        assert!(
            fds <= baseline + 4,
            "run {n}: {fds} descriptors open, {baseline} before the first escaping run"
        );
    }
    assert_eq!(readers(), 0);

    // Clean up: the sleepers are short, but do not leave them.
    for pid in sleepers {
        // SAFETY: a plain signal to a process this test started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}
