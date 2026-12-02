//! Spawning a run's shell and signalling it safely.

use std::io::{self, PipeReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;

use crate::ipc::orphans::Target;
use crate::terminal::session::{SignalOps, SCRUBBED_ENV};

/// A run's process, as the threads that watch it share it.
///
/// Nothing is ever sent to a reaped child's pid or group (the kernel may have
/// given the pid to a stranger): `signal_lock` is held across "still
/// unreaped?" + the signal, and across the waiter's reap, so a signal cannot
/// land between the kernel freeing the pid and `reaped` being set.
pub(super) struct Proc {
    pub pid: u32,
    ops: SignalOps,
    signal_lock: Mutex<()>,
    reaped: AtomicBool,
    /// Wakes the run's ticker (stop requested, run over).
    wake: Sender<()>,
}

impl Proc {
    fn new(pid: u32, ops: SignalOps, wake: Sender<()>) -> Self {
        Self {
            pid,
            ops,
            signal_lock: Mutex::new(()),
            reaped: AtomicBool::new(false),
            wake,
        }
    }

    pub fn wake(&self) {
        let _ = self.wake.send(());
    }

    pub fn is_reaped(&self) -> bool {
        self.reaped.load(Ordering::SeqCst)
    }

    /// Signal the shell's process group (the shell leads it), unless it was
    /// reaped.
    pub fn signal(&self, sig: i32) {
        let _guard = self.signal_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.signal_locked(sig);
    }

    fn signal_locked(&self, sig: i32) {
        if self.reaped.load(Ordering::SeqCst) || !self.ops.is_unreaped(self.pid) {
            return;
        }
        self.ops.deliver(Target::Group(self.pid), sig);
    }

    /// Wait for the shell to exit without reaping it, kill whatever it left in
    /// its group, then reap it under the signal lock. Returns its exit code
    /// (`None` when a signal ended it).
    pub fn wait_and_reap(&self, child: &mut Child) -> Option<i32> {
        crate::terminal::session::wait_until_exited(self.pid);
        let _guard = self.signal_lock.lock().unwrap_or_else(|e| e.into_inner());
        // The shell is a zombie, not reaped: its pid and group are still ours.
        self.signal_locked(libc::SIGKILL);
        let status = child.wait();
        self.reaped.store(true, Ordering::SeqCst);
        status.ok().and_then(|s| s.code())
    }
}

pub(super) struct Spawned {
    pub proc: Proc,
    pub child: Child,
    pub reader: PipeReader,
}

/// `<shell> -l -c <script>` in `cwd`: stdin `/dev/null`, stdout and stderr one
/// pipe, its own process group, the daemon's environment minus
/// [`SCRUBBED_ENV`] with `TERM=dumb`.
pub(super) fn spawn(
    shell: &Path,
    script: &str,
    cwd: &Path,
    ops: SignalOps,
    wake: Sender<()>,
) -> io::Result<Spawned> {
    let (reader, writer) = io::pipe()?;
    let mut cmd = Command::new(shell);
    cmd.arg("-l").arg("-c").arg(script);
    cmd.current_dir(cwd);
    for key in SCRUBBED_ENV {
        cmd.env_remove(key);
    }
    cmd.env("TERM", "dumb");
    cmd.env("TERM_PROGRAM", "Nostromo");
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(writer.try_clone()?);
    cmd.stderr(writer);
    cmd.process_group(0);
    let child = cmd.spawn()?;
    // `cmd` held the write ends: they close with it, so the reader sees EOF
    // once the shell and everything that inherited the pipe is gone.
    drop(cmd);
    let pid = child.id();
    Ok(Spawned {
        proc: Proc::new(pid, ops, wake),
        child,
        reader,
    })
}
