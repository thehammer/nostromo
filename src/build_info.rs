//! Which build this is: the git commit it was compiled from.

/// The short commit sha the binary was built from, with `-dirty` when the tree
/// had uncommitted changes, or `unknown` (a build without git).
pub const GIT_COMMIT: &str = env!("NOSTROMO_GIT_COMMIT");

/// `0.1.0 (abc1234567)`: the version and the commit, for `--version` and the log.
pub fn describe() -> String {
    format!("{} ({GIT_COMMIT})", env!("CARGO_PKG_VERSION"))
}
