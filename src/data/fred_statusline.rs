//! Background runner for `~/.claude/bin/statusline-email-refresh`, so
//! statuslines pick up the new email count soon after an archive or undo.
//!
//! Runs are coalesced: at most one process at a time, and any number of
//! requests arriving during a run cause exactly one more run after it. A run
//! that exceeds the timeout is killed along with its child processes. A missing
//! script or non-zero exit is logged at debug and ignored. Nothing is passed to
//! the script (no arguments, no stdin), and this module touches no Fred state.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::debug;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Handle to the coalescing runner. Clones share one runner. Dropping every
/// handle does not cancel a run that was already requested.
#[derive(Clone)]
pub struct StatuslineRefresher {
    /// One slot: a full channel means a run that has yet to start is already
    /// pending, so further requests are covered by it.
    pending: mpsc::Sender<()>,
}

impl StatuslineRefresher {
    /// Runner for `script` with a 30 s timeout. Needs a tokio runtime.
    pub fn new(script: impl Into<PathBuf>) -> Self {
        Self::with_timeout(script, TIMEOUT)
    }

    fn with_timeout(script: impl Into<PathBuf>, timeout: Duration) -> Self {
        let script = script.into();
        let (pending, mut requests) = mpsc::channel(1);
        tokio::spawn(async move {
            while requests.recv().await.is_some() {
                run(&script, timeout).await;
            }
        });
        Self { pending }
    }

    /// Ask for a run. Never blocks.
    pub fn request(&self) {
        // An error means a run is already pending (or the runtime is gone).
        let _ = self.pending.try_send(());
    }
}

impl Default for StatuslineRefresher {
    fn default() -> Self {
        Self::new(default_script())
    }
}

/// `$HOME/.claude/bin/statusline-email-refresh`.
pub fn default_script() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_default()
        .join(".claude/bin/statusline-email-refresh")
}

/// Run `script` once, killing its whole process group after `timeout`.
async fn run(script: &Path, timeout: Duration) {
    let spawned = Command::new(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return debug!("statusline refresh not started: {e}"),
    };
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => debug!("statusline refresh failed: {status}"),
        Ok(Err(e)) => debug!("statusline refresh not awaited: {e}"),
        Err(_) => {
            debug!("statusline refresh killed after {timeout:?}");
            if let Some(pid) = child.id() {
                // SAFETY: killpg only sends a signal. The child leads its own
                // group and is unreaped, so the id cannot have been reused.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            }
            // Reap it before the next run starts.
            let _ = child.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Instant;
    use tempfile::TempDir;

    /// Generous: only reached when the behaviour is broken.
    const DEADLINE: Duration = Duration::from_secs(20);
    /// How long to watch for something that must not happen.
    const GRACE: Duration = Duration::from_millis(500);

    /// Records `start`, holds until `release` exists, records `end`.
    const GATED: &str = r#"
echo start >> "$D/log"
while [ ! -e "$D/release" ] && [ -d "$D" ]; do sleep 0.02; done
echo end >> "$D/log"
"#;

    /// Write an executable `/bin/sh` script in `dir`; `$D` is that directory.
    ///
    /// A child process does the writing, so this multithreaded test binary never
    /// holds a write descriptor that a concurrent fork could inherit (ETXTBSY).
    fn script(dir: &TempDir, body: &str) -> PathBuf {
        let path = dir.path().join("fake-refresh");
        let mut writer = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn script writer");
        write!(
            writer.stdin.take().expect("writer stdin"),
            "#!/bin/sh\nD=$(dirname \"$0\")\n{body}\n"
        )
        .expect("write script");
        assert!(writer.wait().expect("script writer").success());
        path
    }

    fn lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < DEADLINE, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// True while `pid` is a live process (a zombie counts as dead).
    fn is_running(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with(['Z', 'X'])),
            Err(_) => true,
        }
    }

    #[test]
    fn the_default_script_is_statusline_email_refresh_under_home() {
        let home = dirs_next::home_dir().expect("home dir");
        assert_eq!(
            default_script(),
            home.join(".claude/bin/statusline-email-refresh")
        );
    }

    #[tokio::test]
    async fn a_request_runs_the_script_with_no_arguments_and_no_stdin() {
        let dir = TempDir::new().unwrap();
        let path = script(
            &dir,
            r#"bytes=$(cat | wc -c); echo "args=$# stdin=$((bytes))" >> "$D/log""#,
        );
        let log = dir.path().join("log");

        StatuslineRefresher::new(path).request();

        eventually("the script to run", || !lines(&log).is_empty()).await;
        assert_eq!(lines(&log), ["args=0 stdin=0"]);
    }

    #[tokio::test]
    async fn requests_during_a_run_cause_exactly_one_more_run_after_it() {
        let dir = TempDir::new().unwrap();
        let refresher = StatuslineRefresher::new(script(&dir, GATED));
        let log = dir.path().join("log");

        refresher.request();
        eventually("the first run", || !lines(&log).is_empty()).await;

        let asked = Instant::now();
        for _ in 0..30 {
            refresher.clone().request();
        }
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "request() must not wait for the run in progress"
        );
        tokio::time::sleep(GRACE).await;
        assert_eq!(lines(&log), ["start"], "only one process at a time");

        std::fs::write(dir.path().join("release"), "").unwrap();
        eventually("the follow-up run", || lines(&log).len() >= 4).await;
        tokio::time::sleep(GRACE).await;
        assert_eq!(lines(&log), ["start", "end", "start", "end"]);

        // Idle again: a later request still runs.
        refresher.request();
        eventually("a run after going idle", || lines(&log).len() >= 6).await;
    }

    #[tokio::test]
    async fn a_requested_run_still_happens_after_every_handle_is_dropped() {
        let dir = TempDir::new().unwrap();
        let refresher = StatuslineRefresher::new(script(&dir, GATED));
        let log = dir.path().join("log");

        refresher.request();
        eventually("the first run", || !lines(&log).is_empty()).await;
        refresher.request();
        drop(refresher);

        std::fs::write(dir.path().join("release"), "").unwrap();
        eventually("the pending run", || lines(&log).len() >= 4).await;
        assert_eq!(lines(&log), ["start", "end", "start", "end"]);
    }

    #[tokio::test]
    async fn a_run_past_the_timeout_is_killed_with_its_children_and_does_not_block_later_runs() {
        let dir = TempDir::new().unwrap();
        // The first run hangs on a child process; later runs finish at once.
        let path = script(
            &dir,
            r#"
if [ ! -e "$D/hung" ]; then
  : > "$D/hung"
  sleep 60 &
  echo $! > "$D/pid.tmp" && mv "$D/pid.tmp" "$D/pid"
  wait
  echo survived >> "$D/log"
else
  echo ran >> "$D/log"
fi
"#,
        );
        let refresher = StatuslineRefresher::with_timeout(path, Duration::from_secs(2));
        let pid_file = dir.path().join("pid");
        let log = dir.path().join("log");

        refresher.request();
        eventually("the hung run's child", || pid_file.exists()).await;
        let child: libc::pid_t = lines(&pid_file)[0].parse().expect("child pid");
        refresher.request();

        eventually("the next run", || !lines(&log).is_empty()).await;
        eventually("the hung run's child to be killed", || !is_running(child)).await;
        assert_eq!(lines(&log), ["ran"]);
    }

    #[tokio::test]
    async fn a_missing_script_is_ignored_and_later_requests_still_run() {
        let dir = TempDir::new().unwrap();
        let refresher = StatuslineRefresher::new(dir.path().join("fake-refresh"));
        let log = dir.path().join("log");

        refresher.request();
        tokio::time::sleep(GRACE).await;

        script(&dir, r#"echo ran >> "$D/log""#);
        refresher.request();
        eventually("a run once the script exists", || !lines(&log).is_empty()).await;
    }

    #[tokio::test]
    async fn a_failing_script_is_ignored_and_later_requests_still_run() {
        let dir = TempDir::new().unwrap();
        let path = script(&dir, "echo ran >> \"$D/log\"\nexit 1");
        let refresher = StatuslineRefresher::new(path);
        let log = dir.path().join("log");

        refresher.request();
        eventually("the failing run", || lines(&log).len() == 1).await;
        refresher.request();
        eventually("the run after a failure", || lines(&log).len() == 2).await;
    }
}
