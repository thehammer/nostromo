//! Which build this is: the git commit it was compiled from.

/// The short commit sha the binary was built from, or `unknown` (a build without
/// git). Whether the tree had uncommitted edits is not recorded: see `build.rs`.
pub const GIT_COMMIT: &str = env!("NOSTROMO_GIT_COMMIT");

/// The commit's date in UTC (`YYYY-MM-DD`), or `unknown`.
pub const GIT_DATE: &str = env!("NOSTROMO_GIT_DATE");

/// `0.1.0 (abc1234567)`: the version and the commit, for `--version` and the log.
pub fn describe() -> String {
    format!("{} ({GIT_COMMIT})", env!("CARGO_PKG_VERSION"))
}

/// `distributed` (built into Nostromo.app, `NOSTROMO_BUILD_FLAVOR=distributed`) or `source`
/// (the default: anything built from a checkout).
pub const FLAVOR: &str = env!("NOSTROMO_BUILD_FLAVOR");

/// `0.1.0 (abc1234567) source`: what `nostromd --version` and `nostromo --version` print.
pub fn version_line() -> String {
    format!("{} {FLAVOR}", describe())
}
