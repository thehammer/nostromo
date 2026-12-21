//! Which build is this? The daemon logs the commit it was built from when it
//! starts and the CLI reports it with its version, so a log or a bug report
//! says which build misbehaved.

use std::process::Command;

use nostromo::build_info::{describe, GIT_COMMIT};

#[test]
fn the_build_knows_its_commit_as_one_clean_token() {
    assert!(!GIT_COMMIT.is_empty());
    assert!(
        !GIT_COMMIT.chars().any(char::is_whitespace),
        "a commit that is not a single token cannot be grepped for: {GIT_COMMIT:?}"
    );
}

#[test]
fn describe_gives_the_version_then_the_commit_in_parentheses() {
    assert_eq!(
        describe(),
        format!("{} ({GIT_COMMIT})", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn the_cli_reports_the_commit_with_its_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_nostromo"))
        .arg("--version")
        .output()
        .expect("run the CLI");
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.contains(&describe()),
        "`nostromo --version` said {said:?}, expected it to contain {:?}",
        describe()
    );
}

// ── the build flavor ──────────────────────────────────────────────────────────

#[test]
fn a_build_from_a_checkout_is_the_source_flavor() {
    // NOSTROMO_BUILD_FLAVOR is set only by the app's build phase.
    if std::env::var("NOSTROMO_BUILD_FLAVOR").is_err() {
        assert_eq!(nostromo::build_info::FLAVOR, "source");
    }
    assert!(["source", "distributed"].contains(&nostromo::build_info::FLAVOR));
}

#[test]
fn both_binaries_print_the_flavor_with_their_version() {
    for (bin, name) in [
        (env!("CARGO_BIN_EXE_nostromd"), "nostromd"),
        (env!("CARGO_BIN_EXE_nostromo"), "nostromo"),
    ] {
        let out = Command::new(bin).arg("--version").output().expect(name);
        assert!(out.status.success(), "{name}: {out:?}");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.contains(&nostromo::build_info::version_line()),
            "`{name} --version` said {said:?}, expected {:?}",
            nostromo::build_info::version_line()
        );
        assert!(said.trim_end().ends_with(nostromo::build_info::FLAVOR));
    }
}

// ── the commit follows the checkout, whatever moves it ────────────────────────
//
// `build.rs` is built here, for real, in a scratch crate with a scratch git
// repo: cargo decides when a build script reruns, so the only honest test of
// "the binary names the commit it was built from" is to commit, build and run.
// The bug: a second commit on the same branch left the binary naming the first.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// The repo's real build script, built unchanged.
const BUILD_RS: &str = include_str!("../build.rs");

/// No step of these tests may run longer than this: a stuck cargo or git is a
/// failed test, not a hung suite.
const STEP_LIMIT: Duration = Duration::from_secs(240);

/// Run `cmd` to completion within [`STEP_LIMIT`]; its stdout and stderr.
fn run(mut cmd: Command, what: &str) -> (String, String) {
    let out = tempfile::NamedTempFile::new().unwrap();
    let err = tempfile::NamedTempFile::new().unwrap();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(out.reopen().unwrap()))
        .stderr(Stdio::from(err.reopen().unwrap()))
        .spawn()
        .unwrap_or_else(|e| panic!("{what}: cannot start: {e}"));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > STEP_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what}: still running after {STEP_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let stdout = std::fs::read_to_string(out.path()).unwrap_or_default();
    let stderr = std::fs::read_to_string(err.path()).unwrap_or_default();
    assert!(
        status.success(),
        "{what} failed ({status}):\n{stdout}\n{stderr}"
    );
    (stdout, stderr)
}

/// One crate checkout (a directory with its own build output) to build in.
struct Checkout {
    dir: PathBuf,
    target: PathBuf,
    /// Git must not look above this directory's parent: no repo is wanted.
    no_git_above: Option<PathBuf>,
}

/// What one build produced.
struct Built {
    /// What the built program printed: the commit it was built from.
    said: String,
    /// Cargo's own account of the build ("Compiling ..." when it rebuilt).
    cargo_said: String,
}

impl Checkout {
    fn new(dir: PathBuf, target: PathBuf) -> Self {
        Checkout {
            dir,
            target,
            no_git_above: None,
        }
    }

    /// A git command in this checkout, with no user or system configuration
    /// and an identity of its own.
    fn git_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.args([
            "-c",
            "user.name=Scratch",
            "-c",
            "user.email=scratch@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(&self.dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
        cmd
    }

    fn git(&self, args: &[&str]) -> String {
        run(self.git_cmd(args), &format!("git {args:?}")).0
    }

    /// Write the scratch crate: the real build script and a program that
    /// prints the commit it was built with.
    fn write_crate(&self) {
        std::fs::create_dir_all(self.dir.join("src")).unwrap();
        std::fs::write(
            self.dir.join("Cargo.toml"),
            "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\
             build = \"build.rs\"\n\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(self.dir.join("build.rs"), BUILD_RS).unwrap();
        std::fs::write(
            self.dir.join("src/main.rs"),
            "fn main() {\n    println!(\"{}\", env!(\"NOSTROMO_GIT_COMMIT\"));\n}\n",
        )
        .unwrap();
        std::fs::write(self.dir.join("README.md"), "scratch\n").unwrap();
    }

    fn init_repo(&self) {
        self.git(&["init", "-q", "-b", "main"]);
        self.git(&["add", "-A"]);
        self.commit("first");
    }

    /// A new commit on whatever is checked out. (Empty: the tree does not
    /// change, only the commit, which is all the build is asked to follow.)
    fn commit(&self, message: &str) {
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    /// The commit this checkout is at, as the build is meant to name it.
    fn head(&self) -> String {
        self.git(&["rev-parse", "--short=10", "HEAD"]).trim().into()
    }

    fn build(&self) -> Built {
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .args(["build", "--offline", "--color", "never"])
            .current_dir(&self.dir)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("NOSTROMO_GIT_COMMIT")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR");
        if let Some(ceiling) = &self.no_git_above {
            cargo.env("GIT_CEILING_DIRECTORIES", ceiling);
        }
        let (_, cargo_said) = run(cargo, "cargo build of the scratch crate");
        let (said, _) = run(
            Command::new(self.target.join("debug/scratch")),
            "the scratch program",
        );
        Built {
            said: said.trim().to_string(),
            cargo_said,
        }
    }

    /// Build and require the program to name exactly the commit checked out:
    /// a bare short sha, and nothing (no `-dirty`) after it.
    fn build_names_head(&self, when: &str) -> Built {
        let built = self.build();
        let head = self.head();
        assert_eq!(
            built.said, head,
            "{when}: the binary names {:?} but the checkout is at {head}",
            built.said
        );
        assert!(!built.said.contains("dirty"), "{when}: {:?}", built.said);
        built
    }
}

/// A scratch repo (and a place for build output) under a fresh directory.
///
/// `packed` gives it a `packed-refs` file next to a loose branch ref, as nearly
/// every real checkout has (a clone, a `git gc`). Without one, a build script
/// that watches "wherever `packed-refs` would be" ends up watching the whole of
/// `.git`, which hides a build script that forgot to watch the branch itself.
fn scratch_repo(packed: bool) -> (TempDir, Checkout) {
    let root = TempDir::new().unwrap();
    let repo = Checkout::new(root.path().join("repo"), root.path().join("target"));
    std::fs::create_dir_all(&repo.dir).unwrap();
    repo.write_crate();
    repo.init_repo();
    if packed {
        repo.git(&["pack-refs", "--all"]);
        repo.commit("a loose ref again, beside packed-refs");
        assert!(repo.dir.join(".git/packed-refs").is_file());
        assert!(repo.dir.join(".git/refs/heads/main").is_file());
    }
    (root, repo)
}

#[test]
fn a_new_commit_on_the_same_branch_is_the_commit_the_next_build_names() {
    for packed in [false, true] {
        let (_root, repo) = scratch_repo(packed);
        // Edits on top of the commit are not the build's business: it names the
        // commit, with no `-dirty`.
        std::fs::write(repo.dir.join("README.md"), "scratch, edited\n").unwrap();
        std::fs::write(repo.dir.join("untracked.txt"), "x\n").unwrap();
        let first = repo.build_names_head(&format!("packed={packed}: after the first commit"));
        assert!(
            first.cargo_said.contains("Compiling"),
            "the first build compiled nothing, so what follows proves nothing: {}",
            first.cargo_said
        );

        repo.commit("next");
        repo.build_names_head(&format!(
            "packed={packed}: after a next commit, same branch"
        ));
        repo.commit("and next");
        repo.build_names_head(&format!("packed={packed}: after one more commit"));
    }
}

#[test]
fn a_build_of_an_unchanged_checkout_does_not_rerun_the_build_script() {
    for packed in [false, true] {
        let (_root, repo) = scratch_repo(packed);
        let first = repo.build_names_head("first build");
        assert!(
            first.cargo_said.contains("Compiling"),
            "{}",
            first.cargo_said
        );
        let again = repo.build_names_head("second build, nothing changed");
        assert!(
            !again.cargo_said.contains("Compiling"),
            "packed={packed}: nothing moved, yet cargo rebuilt: {}",
            again.cargo_said
        );
    }

    // And once git has packed the branch ref away (no loose file at all).
    let (_root, repo) = scratch_repo(true);
    repo.git(&["pack-refs", "--all"]);
    assert!(!repo.dir.join(".git/refs/heads/main").exists());
    repo.build_names_head("with the branch ref packed");
    let again = repo.build_names_head("packed, nothing changed");
    assert!(
        !again.cargo_said.contains("Compiling"),
        "nothing moved since the refs were packed, yet cargo rebuilt: {}",
        again.cargo_said
    );
}

#[test]
fn a_commit_made_after_git_packed_the_branch_ref_away_is_still_the_one_named() {
    let (_root, repo) = scratch_repo(false);
    repo.build_names_head("before packing");

    // The branch ref now lives only in packed-refs: a commit makes it loose again.
    repo.git(&["pack-refs", "--all"]);
    repo.build_names_head("with the branch ref packed away");
    repo.commit("after packing");
    repo.build_names_head("a commit after the refs were packed");
    repo.commit("and another");
    repo.build_names_head("a second commit after the refs were packed");
}

#[test]
fn commits_on_a_detached_head_are_the_ones_named() {
    for packed in [false, true] {
        let (_root, repo) = scratch_repo(packed);
        repo.build_names_head("on the branch");

        repo.git(&["checkout", "-q", "--detach"]);
        repo.build_names_head(&format!("packed={packed}: just detached"));
        repo.commit("detached one");
        repo.build_names_head(&format!("packed={packed}: a commit on a detached HEAD"));
        repo.commit("detached two");
        repo.build_names_head(&format!("packed={packed}: a second commit when detached"));
    }
}

#[test]
fn a_linked_worktree_names_its_own_commits() {
    for packed in [false, true] {
        let (root, repo) = scratch_repo(packed);
        let tree = Checkout::new(
            root.path().join("worktree"),
            root.path().join("tree-target"),
        );
        repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            tree.dir.to_str().unwrap(),
        ]);
        // `.git` there is a file pointing into the main repo, not a directory.
        assert!(tree.dir.join(".git").is_file());

        tree.build_names_head(&format!("packed={packed}: the worktree as created"));
        tree.commit("on the feature branch");
        tree.build_names_head(&format!("packed={packed}: a commit in the linked worktree"));
        tree.commit("another on the feature branch");
        tree.build_names_head(&format!("packed={packed}: a second commit in the worktree"));

        // And the main checkout was not moved by any of it.
        repo.build_names_head(&format!("packed={packed}: the main checkout, untouched"));
    }
}

#[test]
fn a_tree_that_is_not_a_git_checkout_builds_and_says_unknown() {
    let root = TempDir::new().unwrap();
    let mut tree = Checkout::new(root.path().join("tarball"), root.path().join("target"));
    // Git must not find a repo in some directory above the scratch one.
    tree.no_git_above = Some(root.path().to_path_buf());
    tree.write_crate();

    let built = tree.build();
    assert_eq!(built.said, "unknown");
}

// ── a branch with a slash in its name, once git packed refs ──────────────────
//
// `git pack-refs --all` (and `git gc`) deletes the then-empty `refs/heads/fix/`
// directory along with the loose ref. A build script that watches only the ref
// file or its parent then watches nothing, and the next commit (which writes a
// new loose ref, leaving HEAD and packed-refs alone) goes unseen.

#[test]
fn a_commit_on_a_slashed_branch_after_pack_refs_is_still_the_one_named() {
    let (_root, repo) = scratch_repo(false);
    repo.git(&["checkout", "-q", "-b", "fix/x"]);
    repo.build_names_head("on fix/x, loose ref");

    repo.git(&["pack-refs", "--all"]);
    assert!(
        !repo.dir.join(".git/refs/heads/fix").exists(),
        "pack-refs was expected to remove the empty fix/ directory"
    );
    repo.build_names_head("fix/x packed away");
    repo.commit("after packing");
    repo.build_names_head("a commit on fix/x after pack-refs");
    repo.commit("and another");
    repo.build_names_head("a second commit on fix/x after pack-refs");
}

#[test]
fn a_linked_worktree_on_a_slashed_branch_names_its_commits_after_pack_refs() {
    let (root, repo) = scratch_repo(false);
    let tree = Checkout::new(
        root.path().join("worktree"),
        root.path().join("tree-target"),
    );
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fix/wt",
        tree.dir.to_str().unwrap(),
    ]);
    tree.build_names_head("the worktree on fix/wt as created");

    repo.git(&["pack-refs", "--all"]);
    assert!(!repo.dir.join(".git/refs/heads/fix").exists());
    tree.build_names_head("fix/wt packed away");
    tree.commit("after packing");
    tree.build_names_head("a commit in the worktree after pack-refs");
    tree.commit("and another");
    tree.build_names_head("a second commit in the worktree after pack-refs");
}
