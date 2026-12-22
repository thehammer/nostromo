//! Records the git commit the binary is built from (`NOSTROMO_GIT_COMMIT`), so
//! the daemon can log which build it is. A build without git (a tarball) gets
//! "unknown"; the build never fails over it.
//!
//! The commit is a short sha and nothing else: whether the tree had edits is
//! not recorded, because cargo has no way to hear about an edit to a tracked
//! file (it does not touch `.git`), so a `-dirty` flag could not be kept right.
//!
//! The script reruns when the commit can have moved: `HEAD` itself (a branch
//! switch), the branch ref it points at (a commit, a pull, a reset on the
//! branch) and `packed-refs` (a ref that git packed). Every path comes from
//! `git rev-parse --git-path`, so a linked worktree (whose `.git` is a file and
//! whose branch refs live in the common dir) works too.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Ask cargo to rerun when `path` changes. A path that does not exist is
/// treated by cargo as always changed (a rebuild every time), so a missing
/// loose ref (git packed it, and `pack-refs` also removes the then-empty
/// `refs/heads/fix/` directory) is watched through its nearest EXISTING
/// ancestor directory instead: cargo scans a watched directory recursively,
/// so the ref (or its parent directory) reappearing anywhere below is a change.
fn rerun_if_changed(path: &str) {
    let p = Path::new(path);
    let watched = p
        .ancestors()
        .find(|a| !a.as_os_str().is_empty() && a.exists());
    if let Some(w) = watched {
        println!("cargo:rerun-if-changed={}", w.display());
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=NOSTROMO_GIT_COMMIT");
    let commit = std::env::var("NOSTROMO_GIT_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| git(&["rev-parse", "--short=10", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=NOSTROMO_GIT_COMMIT={commit}");

    // The build flavor: `distributed` (built into Nostromo.app for someone who installs it) or
    // `source` (everything else, the default).
    println!("cargo:rerun-if-env-changed=NOSTROMO_BUILD_FLAVOR");
    let flavor = match std::env::var("NOSTROMO_BUILD_FLAVOR").ok().as_deref() {
        Some("distributed") => "distributed",
        _ => "source",
    };
    println!("cargo:rustc-env=NOSTROMO_BUILD_FLAVOR={flavor}");

    // The commit's date in UTC (`YYYY-MM-DD`), or "unknown".
    println!("cargo:rerun-if-env-changed=NOSTROMO_GIT_DATE");
    let date = std::env::var("NOSTROMO_GIT_DATE")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| {
            let out = Command::new("git")
                .env("TZ", "UTC")
                .args(["log", "-1", "--format=%cd", "--date=format-local:%Y-%m-%d"])
                .output()
                .ok()?;
            let d = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (out.status.success() && d.len() == 10).then_some(d)
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=NOSTROMO_GIT_DATE={date}");

    // Watch what moves the commit, whichever of these this checkout has.
    if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
        rerun_if_changed(&head);
    }
    // The branch HEAD points at ("HEAD" itself when it is detached).
    if let Some(branch) =
        git(&["rev-parse", "--symbolic-full-name", "HEAD"]).filter(|r| r.starts_with("refs/"))
    {
        if let Some(path) = git(&["rev-parse", "--git-path", &branch]) {
            rerun_if_changed(&path);
        }
    }
    // Only when there is one: its absence is not worth watching `.git` for.
    if let Some(packed) =
        git(&["rev-parse", "--git-path", "packed-refs"]).filter(|p| Path::new(p).exists())
    {
        println!("cargo:rerun-if-changed={packed}");
    }
}
