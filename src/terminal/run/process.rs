//! Spawning a run's shell and signalling it safely.

use std::io::{self, PipeReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::ipc::orphans::{ChildLedger, Target};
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
    /// The orphan ledger this shell's group is in until it is reaped.
    ledger: Option<Arc<ChildLedger>>,
    /// Wakes the run's ticker (stop requested, run over).
    wake: Sender<()>,
}

impl Proc {
    fn new(pid: u32, ops: SignalOps, wake: Sender<()>, ledger: Option<Arc<ChildLedger>>) -> Self {
        Self {
            pid,
            ops,
            signal_lock: Mutex::new(()),
            reaped: AtomicBool::new(false),
            ledger,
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
        // Out of the ledger just before the reap, not after: a crash between the
        // two must not leave a record for a pid that is about to be free. No window
        // opens where a live run is unrecorded: the group has just been sent
        // SIGKILL, under the same signal lock that every other signal to it takes,
        // and the zombie shell keeps the pid until `wait` below.
        self.leave_ledger();
        let status = child.wait();
        self.reaped.store(true, Ordering::SeqCst);
        status.ok().and_then(|s| s.code())
    }

    /// Take the run out of the orphan ledger: its group was just sent SIGKILL
    /// and its shell is about to be reaped. Done before `reaped` is set, so a
    /// shutdown that sees every run reaped sees the ledger without them.
    pub fn leave_ledger(&self) {
        if let Some(ledger) = &self.ledger {
            ledger.forget(self.pid);
        }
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
    ledger: Option<Arc<ChildLedger>>,
) -> io::Result<Spawned> {
    let (reader, writer) = io::pipe()?;
    // Our end never blocks: the reader polls it, so it can let go of the pipe
    // while a process that left the group still holds the other end.
    set_nonblocking(&reader)?;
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
    // Ledgered right here, by the caller's lock (the one that registers the
    // run): a daemon killed after this line leaves a record for the next start
    // to sweep. The window before it is the fork-to-fsync gap, milliseconds.
    if let Some(ledger) = &ledger {
        ledger.record_run(pid);
    }
    Ok(Spawned {
        proc: Proc::new(pid, ops, wake, ledger),
        child,
        reader,
    })
}

fn set_nonblocking(reader: &PipeReader) -> io::Result<()> {
    let fd = reader.as_raw_fd();
    // SAFETY: `fd` is a descriptor `reader` owns for the whole call.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above; this changes only the descriptor's own status flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What one look at the output pipe found.
pub(super) enum Read1 {
    Data(usize),
    /// Every writer is gone and everything was read.
    Eof,
    /// Nothing arrived in the wait.
    Idle,
}

/// Wait up to `wait_ms` for the pipe to have something, and read it.
pub(super) fn read_some(
    reader: &mut PipeReader,
    buf: &mut [u8],
    wait_ms: i32,
) -> io::Result<Read1> {
    let mut fds = libc::pollfd {
        fd: reader.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid `pollfd` for the one descriptor counted.
    let ready = unsafe { libc::poll(&mut fds, 1, wait_ms) };
    if ready < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(Read1::Idle)
        } else {
            Err(e)
        };
    }
    if ready == 0 {
        return Ok(Read1::Idle);
    }
    match reader.read(buf) {
        Ok(0) => Ok(Read1::Eof),
        Ok(n) => Ok(Read1::Data(n)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(Read1::Idle)
        }
        Err(e) => Err(e),
    }
}
