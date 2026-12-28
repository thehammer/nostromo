//! The hidden `perri-run` session is boxed in from the moment the session
//! manager exists, not only once a run has registered its restrictions: a
//! client, a respawn or a restart that starts that tag before any run is
//! restricted the same way. And the git settings the run forces reach the
//! spawned process by value.
//!
//! Driven end to end against a fake `claude` that writes down the arguments
//! and the environment it was started with (like `tests/session_restrictions.rs`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use nostromo::ipc::session_manager::{SessionManager, CLAUDE_BIN_ENV};
use nostromo::perri_run::{
    default_perri_run_restrictions, PERRI_RUN_CLI_ENV, PERRI_RUN_GIT_ENV, PERRI_RUN_TAG,
};

// ── a fake claude that records its argv and its environment ───────────────────

/// Writes every run's environment to `<log dir>/<view name>.env` and its argv to
/// `<log dir>/<view name>.argv` (one argument per line, each run closed by
/// `--END--`), then idles until its stdin closes.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
name=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-n" ]; then name="$a"; fi
  prev="$a"
done
env > "@LOGDIR@/$name.env"
out="@LOGDIR@/$name.argv"
for a in "$@"; do printf '%s\n' "$a" >> "$out"; done
printf '%s\n' '--END--' >> "$out"
while IFS= read -r line; do :; done
"#;

static FAKE_DIR: OnceLock<PathBuf> = OnceLock::new();

fn install_fake_claude() -> &'static PathBuf {
    FAKE_DIR.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("nostromo-perri-run-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("fake claude dir");
        let script = dir.join("claude");
        std::fs::write(
            &script,
            FAKE_CLAUDE.replace("@LOGDIR@", dir.to_str().expect("utf8 temp dir")),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var(CLAUDE_BIN_ENV, &script);
        dir
    })
}

/// The argument list of the first run of the fake `view` (waits, bounded).
async fn argv_of(view: &str) -> Vec<String> {
    let path = install_fake_claude().join(format!("{view}.argv"));
    for _ in 0..400 {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if let Some(first) = text
            .split("--END--\n")
            .next()
            .filter(|_| text.ends_with("--END--\n"))
        {
            return first.lines().map(String::from).collect();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the fake claude `{view}` never recorded a run");
}

/// The environment the fake `view` was started with.
async fn env_of(view: &str) -> BTreeMap<String, String> {
    // The environment is written before the arguments, so once the arguments
    // are there the environment is too.
    argv_of(view).await;
    let path = install_fake_claude().join(format!("{view}.env"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == flag)?;
    args.get(at + 1).map(String::as_str)
}

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// A manager that stops every fake claude it started when it goes out of scope,
/// a failed assertion included.
struct Mgr(SessionManager);

impl std::ops::Deref for Mgr {
    type Target = SessionManager;
    fn deref(&self) -> &SessionManager {
        &self.0
    }
}

impl std::ops::DerefMut for Mgr {
    fn deref_mut(&mut self) -> &mut SessionManager {
        &mut self.0
    }
}

impl Drop for Mgr {
    fn drop(&mut self) {
        self.0.kill_all_on_shutdown();
    }
}

fn manager() -> (Mgr, tempfile::TempDir) {
    install_fake_claude();
    let dir = tempfile::tempdir().unwrap();
    (
        Mgr(SessionManager::with_store_path(
            dir.path().join("daemon-sessions.json"),
        )),
        dir,
    )
}

/// Start a session under the run's tag the way a client (not the runner)
/// would: no `restrict_tag` call first.
fn spawn_before_any_run(mgr: &mut Mgr, view: &str, cwd: PathBuf) {
    mgr.spawn_session(
        PERRI_RUN_TAG.into(),
        "perri".into(),
        view.into(),
        Some(cwd),
        None,
        false,
    )
    .expect("the session starts");
}

// ── the tag is restricted from construction ───────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_perri_run_tag_is_restricted_from_the_moment_the_manager_exists() {
    let (mgr, _dir) = manager();
    assert_eq!(
        mgr.restrictions_for(PERRI_RUN_TAG),
        Some(&default_perri_run_restrictions())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_perri_run_session_started_before_any_run_has_no_permission_bypass_and_only_the_run_s_tools(
) {
    let (mut mgr, dir) = manager();
    let view = "perri-run-before-any-run";

    spawn_before_any_run(&mut mgr, view, dir.path().to_path_buf());

    let args = argv_of(view).await;
    assert!(!has(&args, "--dangerously-skip-permissions"), "{args:?}");
    assert_eq!(
        value_of(&args, "--permission-prompt-tool"),
        Some("stdio"),
        "its prompts go to the daemon's broker: {args:?}"
    );
    assert_eq!(
        value_of(&args, "--setting-sources"),
        Some("project"),
        "{args:?}"
    );
    assert_eq!(
        value_of(&args, "--allowedTools"),
        Some(
            default_perri_run_restrictions()
                .allowed_tools
                .join(",")
                .as_str()
        ),
        "{args:?}"
    );
}

// ── the git settings reach the process by value ───────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_git_settings_the_run_forces_are_in_the_spawned_session_s_environment() {
    let (mut mgr, dir) = manager();
    let view = "perri-run-git-env";

    spawn_before_any_run(&mut mgr, view, dir.path().to_path_buf());

    let env = env_of(view).await;
    // Literally, so that a changed constant cannot make this vacuous.
    for (key, value) in [
        ("GIT_CONFIG_COUNT", "9"),
        ("GIT_CONFIG_KEY_0", "safe.bareRepository"),
        ("GIT_CONFIG_VALUE_0", "explicit"),
        ("GIT_CONFIG_KEY_1", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_1", "false"),
        ("GIT_CONFIG_KEY_2", "core.hooksPath"),
        ("GIT_CONFIG_VALUE_2", "/dev/null"),
        ("GIT_ALLOW_PROTOCOL", "https:file"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_LFS_SKIP_SMUDGE", "1"),
        ("GH_HOST", "github.com"),
    ] {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some(value),
            "{key} in the session's environment"
        );
    }
    // And whatever the constant holds, all of it.
    for (key, value) in PERRI_RUN_GIT_ENV {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some(value),
            "{key} in the session's environment"
        );
    }
}

// ── every Bash command starts in the scratch directory ────────────────────────

/// The policy judges a relative path from the scratch directory, so a `cd` of
/// an earlier command must not still hold: the CLI goes back to the session's
/// working directory after every Bash command.
const START_IN_SCRATCH: (&str, &str) = ("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR", "1");

#[test]
fn the_run_s_cli_settings_keep_a_cd_from_carrying_over_to_the_next_command() {
    assert!(
        PERRI_RUN_CLI_ENV.contains(&START_IN_SCRATCH),
        "{PERRI_RUN_CLI_ENV:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_settings_the_run_forces_are_in_the_spawned_session_s_environment() {
    let (mut mgr, dir) = manager();
    let view = "perri-run-cli-env";

    spawn_before_any_run(&mut mgr, view, dir.path().to_path_buf());

    let env = env_of(view).await;
    // Literally, then whatever the constant holds.
    for (key, value) in [START_IN_SCRATCH, ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")]
        .into_iter()
        .chain(PERRI_RUN_CLI_ENV)
    {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some(value),
            "{key} in the session's environment"
        );
    }
}
