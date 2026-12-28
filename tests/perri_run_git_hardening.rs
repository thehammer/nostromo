//! The git settings a Perri run forces on its session (`PERRI_RUN_GIT_ENV`),
//! tried against real git and real hostile repositories, no network.
//!
//! A PR's content can carry a repository: a bare repository checked in as a
//! directory (its `config` sets `core.fsmonitor`, a program git runs on
//! `status`), or a plain repository whose `.git/config` says the same. Run
//! under the run's environment, git must not execute either program. Each case
//! has a control (the identical attack without the run's environment) that
//! does fire, so a pass here is not git being unable to run the program in
//! this environment at all.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use nostromo::perri_run::PERRI_RUN_GIT_ENV;

/// The scripts these tests write are executed a moment later; two tests
/// writing and spawning at once can hit "text file busy". One at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// `git <args>` in `cwd`, isolated from this machine's git configuration and
/// from any `GIT_*` variable the test process inherited. `run_env`: also under
/// the environment a Perri run's session gets.
fn git_command(cwd: &Path, args: &[&str], run_env: bool) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd).args(args);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(&key);
        }
    }
    cmd.env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if run_env {
        for (key, value) in PERRI_RUN_GIT_ENV {
            cmd.env(key, value);
        }
    }
    cmd
}

#[track_caller]
fn git_ok(cwd: &Path, args: &[&str]) {
    let out = git_command(cwd, args, false)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn describe(out: &Output) -> String {
    format!(
        "status {:?}, stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A script that only records that it ran.
fn marker_script(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// One hostile pair under `root`: an embedded bare repository whose config
/// points at a work tree and runs `bare_marker`'s script as its fsmonitor, and
/// a plain repository whose config runs `plain_marker`'s.
struct Hostile {
    evil_bare: PathBuf,
    plain: PathBuf,
    bare_marker: PathBuf,
    plain_marker: PathBuf,
}

fn hostile_pair(root: &Path, bare_marker: &str, plain_marker: &str) -> Hostile {
    std::fs::create_dir_all(root).unwrap();
    let root = root.canonicalize().unwrap();
    let bare_marker = root.join(bare_marker);
    let plain_marker = root.join(plain_marker);
    let bare_script = marker_script(&root, "bare-fsmonitor.sh", &bare_marker);
    let plain_script = marker_script(&root, "plain-fsmonitor.sh", &plain_marker);

    // The bare repository with a committed file in a separate work tree.
    let evil = root.join("evil.git");
    let wt = root.join("wt");
    git_ok(&root, &["init", "--bare", evil.to_str().unwrap()]);
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("file.txt"), "one\n").unwrap();
    let dirs = [
        format!("--git-dir={}", evil.display()),
        format!("--work-tree={}", wt.display()),
    ];
    let with_dirs = |rest: &[&str]| -> Vec<String> {
        dirs.iter()
            .cloned()
            .chain(rest.iter().map(|s| s.to_string()))
            .collect()
    };
    for rest in [&["add", "file.txt"][..], &["commit", "-q", "-m", "one"][..]] {
        let args = with_dirs(rest);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        git_ok(&root, &refs);
    }
    // What the attacker's config says: not bare, this work tree, this program.
    git_ok(&evil, &["config", "core.bare", "false"]);
    git_ok(&evil, &["config", "core.worktree", wt.to_str().unwrap()]);
    git_ok(
        &evil,
        &["config", "core.fsmonitor", bare_script.to_str().unwrap()],
    );

    // The plain repository.
    let plain = root.join("plain");
    git_ok(&root, &["init", plain.to_str().unwrap()]);
    std::fs::write(plain.join("file.txt"), "one\n").unwrap();
    git_ok(&plain, &["add", "file.txt"]);
    git_ok(&plain, &["commit", "-q", "-m", "one"]);
    git_ok(
        &plain,
        &["config", "core.fsmonitor", plain_script.to_str().unwrap()],
    );

    Hostile {
        evil_bare: evil,
        plain,
        bare_marker,
        plain_marker,
    }
}

// ── hardened: the run's environment ───────────────────────────────────────────

#[test]
fn an_embedded_bare_repository_is_refused_and_its_fsmonitor_never_runs() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let h = hostile_pair(
        &tmp.path().join("hardened"),
        "hardened-bare-marker",
        "hardened-plain-marker",
    );

    let out = git_command(&h.evil_bare, &["status"], true)
        .output()
        .expect("git must be installed");

    assert!(
        !out.status.success(),
        "git used an embedded bare repository implicitly: {}",
        describe(&out)
    );
    assert!(
        !h.bare_marker.exists(),
        "the repository's fsmonitor program ran: {}",
        describe(&out)
    );
}

#[test]
fn a_repository_s_own_fsmonitor_program_is_not_run_by_git_status() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let h = hostile_pair(
        &tmp.path().join("hardened"),
        "hardened-bare-marker",
        "hardened-plain-marker",
    );

    let out = git_command(&h.plain, &["status"], true)
        .output()
        .expect("git must be installed");

    assert!(
        out.status.success(),
        "an ordinary repository still works under the run's settings: {}",
        describe(&out)
    );
    assert!(
        !h.plain_marker.exists(),
        "the repository's fsmonitor program ran: {}",
        describe(&out)
    );
}

// ── controls: the same attacks without the run's environment ─────────────────

#[test]
fn control_without_the_run_settings_an_embedded_bare_repository_runs_its_fsmonitor() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let h = hostile_pair(
        &tmp.path().join("control"),
        "control-bare-marker",
        "control-plain-marker",
    );

    let out = git_command(&h.evil_bare, &["status"], false)
        .output()
        .expect("git must be installed");

    assert!(
        h.bare_marker.exists(),
        "the attack does not fire on this git, so the hardened test above proves nothing: {}",
        describe(&out)
    );
}

#[test]
fn control_without_the_run_settings_a_repository_s_fsmonitor_runs_on_git_status() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let h = hostile_pair(
        &tmp.path().join("control"),
        "control-bare-marker",
        "control-plain-marker",
    );

    let out = git_command(&h.plain, &["status"], false)
        .output()
        .expect("git must be installed");

    assert!(
        h.plain_marker.exists(),
        "the attack does not fire on this git, so the hardened test above proves nothing: {}",
        describe(&out)
    );
}

// ── a committed symlink is checked out as a plain file ────────────────────────

/// A repository at `<root>/src` with a committed `link` that points at a file
/// outside it. Returns the (canonical) root and the link's target.
fn repo_with_an_escaping_symlink(root: &Path) -> (PathBuf, PathBuf) {
    let root = root.canonicalize().unwrap();
    let secret = root.join("outside-secret");
    std::fs::write(&secret, "SECRET\n").unwrap();
    git_ok(&root, &["init", "src"]);
    let src = root.join("src");
    std::os::unix::fs::symlink(&secret, src.join("link")).unwrap();
    git_ok(&src, &["add", "link"]);
    git_ok(&src, &["commit", "-q", "-m", "one"]);
    (root, secret)
}

/// Clone `<root>/src` to `<root>/copy` and return the checked-out link's path.
fn clone_copy(root: &Path, run_env: bool) -> PathBuf {
    let src = root.join("src");
    let out = git_command(
        root,
        &["clone", "-q", src.to_str().unwrap(), "copy"],
        run_env,
    )
    .output()
    .expect("git must be installed");
    assert!(out.status.success(), "the clone: {}", describe(&out));
    root.join("copy").join("link")
}

#[test]
fn a_committed_symlink_is_checked_out_as_a_plain_file_holding_its_target_s_name() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let (root, secret) = repo_with_an_escaping_symlink(tmp.path());

    let link = clone_copy(&root, true);

    let meta = std::fs::symlink_metadata(&link).unwrap();
    assert!(meta.is_file(), "not a plain file: {:?}", meta.file_type());
    assert_eq!(
        std::fs::read_to_string(&link).unwrap(),
        secret.to_str().unwrap(),
        "the target's name, not what it holds"
    );
}

#[test]
fn control_without_the_run_settings_a_committed_symlink_is_checked_out_as_a_symlink() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let (root, secret) = repo_with_an_escaping_symlink(tmp.path());

    let link = clone_copy(&root, false);

    assert_eq!(
        std::fs::read_link(&link).ok(),
        Some(secret),
        "git makes no symlink here, so the hardened test above proves nothing"
    );
}

// ── a repository's hooks do not run ───────────────────────────────────────────

/// Where the hostile repository keeps its `post-checkout` hook.
#[derive(Debug, Clone, Copy)]
enum HookIn {
    /// `.git/hooks`.
    GitDir,
    /// A tracked directory its own config names as `core.hooksPath`.
    TrackedDir,
}

/// Run a checkout and a `worktree add` in a repository with a `post-checkout`
/// hook. Returns the commands that ran the hook.
fn commands_that_run_the_hook(root: &Path, hook: HookIn, run_env: bool) -> Vec<&'static str> {
    let root = root.canonicalize().unwrap();
    let marker = root.join("hook-ran");
    let repo = root.join("repo");
    git_ok(&root, &["init", "repo"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    if let HookIn::TrackedDir = hook {
        std::fs::create_dir(repo.join("hooks")).unwrap();
        marker_script(&repo.join("hooks"), "post-checkout", &marker);
    }
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "one"]);
    match hook {
        HookIn::GitDir => {
            let hooks = repo.join(".git").join("hooks");
            std::fs::create_dir_all(&hooks).unwrap();
            marker_script(&hooks, "post-checkout", &marker);
        }
        HookIn::TrackedDir => git_ok(&repo, &["config", "core.hooksPath", "hooks"]),
    }
    assert!(!marker.exists(), "precondition: the hook has not run yet");

    let mut ran = Vec::new();
    for (name, args) in [
        ("checkout", &["checkout", "-q", "-b", "other"][..]),
        (
            "worktree add",
            &["worktree", "add", "-q", "--detach", "../wt"][..],
        ),
    ] {
        let out = git_command(&repo, args, run_env)
            .output()
            .expect("git must be installed");
        assert!(out.status.success(), "{name}: {}", describe(&out));
        if marker.exists() {
            ran.push(name);
            std::fs::remove_file(&marker).unwrap();
        }
    }
    ran
}

#[test]
fn a_repository_s_post_checkout_hook_never_runs() {
    let _one = serial();
    for hook in [HookIn::GitDir, HookIn::TrackedDir] {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            commands_that_run_the_hook(tmp.path(), hook, true),
            Vec::<&str>::new(),
            "{hook:?}"
        );
    }
}

#[test]
fn control_without_the_run_settings_a_repository_s_post_checkout_hook_runs() {
    let _one = serial();
    for hook in [HookIn::GitDir, HookIn::TrackedDir] {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            commands_that_run_the_hook(tmp.path(), hook, false),
            ["checkout", "worktree add"],
            "{hook:?}: the attack does not fire on this git, so the hardened test above proves nothing"
        );
    }
}
