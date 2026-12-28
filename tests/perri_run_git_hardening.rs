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
//!
//! The same goes for git-lfs: an operator who ran `git lfs install` has its
//! filter in their global config, and a PR's `.gitattributes` and
//! `.lfsconfig` then choose a host for it to contact on clone, checkout, diff
//! and status. A fake `git-lfs` and a local listener stand in for both.

use std::net::TcpListener;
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

// ── git-lfs never runs, so a PR cannot choose a host for it to contact ───────

/// What big.bin holds in the source repository: an LFS pointer.
const LFS_POINTER: &str = "version https://git-lfs.github.com/spec/v1\n\
oid sha256:1111111111111111111111111111111111111111111111111111111111111111\n\
size 12345\n";

/// The operator's global config after `git lfs install`.
#[derive(Debug, Clone, Copy)]
enum LfsInstall {
    /// As a current git-lfs writes it.
    WithProcess,
    /// Only the one-file-at-a-time filters.
    CleanAndSmudgeOnly,
}

const LFS_INSTALLS: [LfsInstall; 2] = [LfsInstall::WithProcess, LfsInstall::CleanAndSmudgeOnly];

/// An operator with git-lfs installed, and a hostile repository at
/// `<root>/src` whose `.lfsconfig` names a listener this test owns.
struct Lfs {
    root: PathBuf,
    global: PathBuf,
    path: std::ffi::OsString,
    marker: PathBuf,
    listener: TcpListener,
}

impl Lfs {
    fn new(root: &Path, install: LfsInstall) -> Lfs {
        use std::os::unix::fs::PermissionsExt;
        let root = root.canonicalize().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();

        // The fake records that it ran, then "contacts the LFS server".
        let marker = root.join("git-lfs-ran");
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let fake = bin.join("git-lfs");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/bash\ntouch '{}'\nexec 3<>/dev/tcp/127.0.0.1/{port}\nexit 1\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::env::var_os("PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old))).unwrap();

        let process = match install {
            LfsInstall::WithProcess => "\tprocess = git-lfs filter-process\n",
            LfsInstall::CleanAndSmudgeOnly => "",
        };
        let global = root.join("operator-gitconfig");
        std::fs::write(
            &global,
            format!(
                "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\
                 \tsmudge = git-lfs smudge -- %f\n{process}\trequired = true\n"
            ),
        )
        .unwrap();

        // Built with no filter configured, so big.bin is committed as is.
        git_ok(&root, &["init", "src"]);
        let src = root.join("src");
        std::fs::write(
            src.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        std::fs::write(
            src.join(".lfsconfig"),
            format!("[lfs]\n\turl = http://127.0.0.1:{port}/\n"),
        )
        .unwrap();
        std::fs::write(src.join("big.bin"), LFS_POINTER).unwrap();
        git_ok(&src, &["add", "."]);
        git_ok(&src, &["commit", "-q", "-m", "one"]);

        Lfs {
            root,
            global,
            path,
            marker,
            listener,
        }
    }

    /// `git <args>` as the operator, with or without the run's environment.
    fn git(&self, cwd: &Path, args: &[&str], run_env: bool) -> Output {
        git_command(cwd, args, run_env)
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("PATH", &self.path)
            .output()
            .expect("git must be installed")
    }

    /// Whether git-lfs ran, and whether anything connected. No waiting: the
    /// fake has exited with git, and the kernel queues a completed connect.
    fn contact(&self) -> (bool, bool) {
        (self.marker.exists(), self.listener.accept().is_ok())
    }

    /// A clone made before the operator installed git-lfs.
    fn plain_clone(&self) -> PathBuf {
        git_ok(&self.root, &["clone", "-q", "src", "copy"]);
        self.root.join("copy")
    }

    /// `plain_clone` with big.bin edited. Same length, so git has to read the
    /// content (through the clean filter) to know it changed.
    fn modified_clone(&self) -> PathBuf {
        let copy = self.plain_clone();
        std::fs::write(copy.join("big.bin"), LFS_POINTER.replace('1', "2")).unwrap();
        copy
    }

    #[track_caller]
    fn assert_untouched(&self, what: &str, out: &Output) {
        assert!(
            out.status.success(),
            "{what} under the run's settings: {}",
            describe(out)
        );
        assert_eq!(
            self.contact(),
            (false, false),
            "{what}: (git-lfs ran, its host was contacted): {}",
            describe(out)
        );
    }

    #[track_caller]
    fn assert_fired(&self, what: &str, out: &Output) {
        assert_eq!(
            self.contact(),
            (true, true),
            "{what}: the attack does not fire on this git, so the hardened test proves nothing: {}",
            describe(out)
        );
    }
}

fn assert_holds_the_pointer(file: &Path) {
    assert_eq!(std::fs::read_to_string(file).unwrap(), LFS_POINTER);
}

#[test]
fn a_clone_never_runs_git_lfs_and_checks_out_the_pointer() {
    let _one = serial();
    for install in LFS_INSTALLS {
        let tmp = tempfile::tempdir().unwrap();
        let lfs = Lfs::new(tmp.path(), install);

        let out = lfs.git(&lfs.root, &["clone", "-q", "src", "copy"], true);

        lfs.assert_untouched(&format!("clone, {install:?}"), &out);
        assert_holds_the_pointer(&lfs.root.join("copy/big.bin"));
    }
}

#[test]
fn a_worktree_add_never_runs_git_lfs_and_checks_out_the_pointer() {
    let _one = serial();
    for install in LFS_INSTALLS {
        let tmp = tempfile::tempdir().unwrap();
        let lfs = Lfs::new(tmp.path(), install);
        let copy = lfs.plain_clone();

        let out = lfs.git(&copy, &["worktree", "add", "-q", "--detach", "../wt"], true);

        lfs.assert_untouched(&format!("worktree add, {install:?}"), &out);
        assert_holds_the_pointer(&lfs.root.join("wt/big.bin"));
    }
}

#[test]
fn a_diff_or_status_of_a_modified_lfs_file_never_runs_git_lfs() {
    let _one = serial();
    for install in LFS_INSTALLS {
        for (args, shows) in [
            (&["diff"][..], "+oid sha256:2222"),
            (&["status", "--porcelain"][..], " M big.bin"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let lfs = Lfs::new(tmp.path(), install);
            let copy = lfs.modified_clone();

            let out = lfs.git(&copy, args, true);

            lfs.assert_untouched(&format!("{args:?}, {install:?}"), &out);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(stdout.contains(shows), "{args:?}, {install:?}: {stdout}");
        }
    }
}

// Controls. git may exit nonzero: the filter is `required` and the fake fails.

#[test]
fn control_without_the_run_settings_a_clone_runs_git_lfs_which_contacts_the_host() {
    let _one = serial();
    for install in LFS_INSTALLS {
        let tmp = tempfile::tempdir().unwrap();
        let lfs = Lfs::new(tmp.path(), install);

        let out = lfs.git(&lfs.root, &["clone", "-q", "src", "copy"], false);

        lfs.assert_fired(&format!("clone, {install:?}"), &out);
    }
}

#[test]
fn control_without_the_run_settings_a_worktree_add_runs_git_lfs_which_contacts_the_host() {
    let _one = serial();
    for install in LFS_INSTALLS {
        let tmp = tempfile::tempdir().unwrap();
        let lfs = Lfs::new(tmp.path(), install);
        let copy = lfs.plain_clone();

        let out = lfs.git(
            &copy,
            &["worktree", "add", "-q", "--detach", "../wt"],
            false,
        );

        lfs.assert_fired(&format!("worktree add, {install:?}"), &out);
    }
}

#[test]
fn control_without_the_run_settings_diff_and_status_run_git_lfs_which_contacts_the_host() {
    let _one = serial();
    for install in LFS_INSTALLS {
        for args in [&["diff"][..], &["status", "--porcelain"][..]] {
            let tmp = tempfile::tempdir().unwrap();
            let lfs = Lfs::new(tmp.path(), install);
            let copy = lfs.modified_clone();

            let out = lfs.git(&copy, args, false);

            lfs.assert_fired(&format!("{args:?}, {install:?}"), &out);
        }
    }
}
