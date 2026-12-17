//! Every agent session's `claude` is started with `NOSTROMO_AGENT_SESSION=<its
//! focus tag>` (G2w). The tunnel watcher reads it to tie an SSM/ECS process the
//! agent started, and then re-parented, back to the session that started it.
//!
//! The session is a `/bin/sh` stub (never the real CLI) that writes its own
//! environment to a file. The user-terminal side (the variable is scrubbed from
//! every shell the operator types in) is in `src/terminal/tests.rs`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nostromo::ipc::SessionManager;

/// The stub: write the environment where the test can read it whole, then idle
/// reading stdin like a session does.
fn stub_script(out: &Path) -> String {
    format!(
        "env > '{out}.tmp' && mv '{out}.tmp' '{out}'; while IFS= read -r line; do :; done",
        out = out.display()
    )
}

struct Sessions {
    dir: tempfile::TempDir,
    mgr: SessionManager,
}

impl Sessions {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_store_path(dir.path().join("sessions.json"));
        Sessions { dir, mgr }
    }

    /// Start a stub session for `tag`; the file its environment lands in.
    fn spawn(&mut self, tag: &str) -> PathBuf {
        let out = self.dir.path().join(format!("{tag}.env"));
        self.mgr
            .spawn_program_for_test(
                tag,
                PathBuf::from("/bin/sh"),
                vec!["-c".into(), stub_script(&out)],
            )
            .expect("spawn the stub session");
        out
    }
}

impl Drop for Sessions {
    fn drop(&mut self) {
        self.mgr.kill_all_on_shutdown();
    }
}

async fn environment_of(file: &Path) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !file.exists() {
        assert!(
            Instant::now() < deadline,
            "the stub session never wrote its environment"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_session_is_started_with_its_focus_tag_in_its_environment() {
    let mut sessions = Sessions::new();

    let out = sessions.spawn("cody-fixture");
    let env = environment_of(&out).await;

    assert!(
        env.iter()
            .any(|l| l == "NOSTROMO_AGENT_SESSION=cody-fixture"),
        "the session's environment names its tag"
    );
    assert_eq!(
        env.iter()
            .filter(|l| l.starts_with("NOSTROMO_AGENT_SESSION="))
            .count(),
        1,
        "exactly once"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_agent_session_carries_its_own_tag() {
    let mut sessions = Sessions::new();

    let first = sessions.spawn("cody-fixture");
    let second = sessions.spawn("cody-other");
    let (a, b) = (environment_of(&first).await, environment_of(&second).await);

    assert!(a.iter().any(|l| l == "NOSTROMO_AGENT_SESSION=cody-fixture"));
    assert!(b.iter().any(|l| l == "NOSTROMO_AGENT_SESSION=cody-other"));
    assert!(!a.iter().any(|l| l.contains("cody-other")));
    assert!(!b.iter().any(|l| l.contains("cody-fixture")));
}
