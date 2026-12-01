//! Records the git commit the binary is built from (`NOSTROMO_GIT_COMMIT`), so
//! the daemon can log which build it is. A build without git (a tarball) gets
//! "unknown"; the build never fails over it.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=NOSTROMO_GIT_COMMIT");
    let commit = std::env::var("NOSTROMO_GIT_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| {
            let sha = git(&["rev-parse", "--short=10", "HEAD"]).filter(|s| !s.is_empty())?;
            let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
                .is_some_and(|s| !s.is_empty());
            Some(if dirty { format!("{sha}-dirty") } else { sha })
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=NOSTROMO_GIT_COMMIT={commit}");
    if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head}");
    }
}
