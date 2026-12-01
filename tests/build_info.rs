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
