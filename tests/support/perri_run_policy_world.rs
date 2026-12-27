//! Real directories for the Perri run policy's path tests: a run's scratch
//! directory, an operator's home with review rules and a transcript directory,
//! and a directory outside both that holds a secret.
//!
//! Shared by `tests/perri_run_bash_scope.rs` and `tests/perri_run_symlinks.rs`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use nostromo::data::work::picks::transcript_dir_for;
use nostromo::perri_run::policy::decide_for_home;
use nostromo::perri_run::{DenyWhy, RunVerdict};
use serde_json::{json, Value};
use tempfile::TempDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Allow,
    /// Refused as a read outside what the run may read (`path_not_allowed`).
    PathDenied,
    /// Refused; the reason is not pinned.
    AnyDeny,
}

pub const ALLOW: Want = Want::Allow;
pub const PNA: Want = Want::PathDenied;
pub const ANY: Want = Want::AnyDeny;

pub fn matches(want: Want, got: RunVerdict) -> bool {
    match want {
        Want::Allow => got == RunVerdict::Allow,
        Want::PathDenied => got == RunVerdict::Deny(DenyWhy::PathNotAllowed),
        Want::AnyDeny => matches!(got, RunVerdict::Deny(_)),
    }
}

/// In a row `<scratch>`, `<home>`, `<outside>` and `<transcripts>` stand for
/// this world's directories.
pub struct PolicyWorld {
    pub scratch: PathBuf,
    pub home: PathBuf,
    pub outside: PathBuf,
    pub transcripts: PathBuf,
    _root: TempDir,
}

pub fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

pub fn link(at: &Path, target: impl AsRef<Path>) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

impl PolicyWorld {
    /// No symlink anywhere below the (canonical) root.
    pub fn new() -> PolicyWorld {
        let root = TempDir::new().unwrap();
        // On macOS the temp dir is spelled through a symlink (`/var`).
        let base = root.path().canonicalize().unwrap();
        let scratch = base.join("nostromo-perri-run-abc");
        let home = base.join("home");
        let outside = base.join("outside");
        write(&scratch.join("f"), "one\n");
        write(&scratch.join("f.json"), "{}\n");
        write(&scratch.join("src/x.rs"), "fn main() {}\n");
        write(&scratch.join("wt/pr1/x.rs"), "fn main() {}\n");
        write(&scratch.join("app/[slug]/page.tsx"), "x\n");
        // A sibling whose name starts with the scratch directory's.
        write(&base.join("nostromo-perri-run-abcdef/secret"), "SECRET\n");
        write(&outside.join("secret"), "SECRET\n");
        write(&home.join(".aws/credentials"), "SECRET\n");
        write(&home.join(".ssh/x"), "SECRET\n");
        write(&home.join(".claude/settings.json"), "{}\n");
        write(&home.join(".claude/projects/other/s.jsonl"), "{}\n");
        let l1 = home.join(".claude/layers/l1/knowledge");
        write(&l1.join("people.yml"), "x\n");
        write(&l1.join("review/sample-app.md"), "rules\n");
        let transcripts = transcript_dir_for(&home.join(".claude/projects"), &scratch);
        write(&transcripts.join("session.jsonl"), "{}\n");
        PolicyWorld {
            scratch,
            home,
            outside,
            transcripts,
            _root: root,
        }
    }

    pub fn fill(&self, row: &str) -> String {
        row.replace("<scratch>", self.scratch.to_str().unwrap())
            .replace("<home>", self.home.to_str().unwrap())
            .replace("<outside>", self.outside.to_str().unwrap())
            .replace("<transcripts>", self.transcripts.to_str().unwrap())
    }

    pub fn bash(&self, command: &str) -> RunVerdict {
        self.tool("Bash", &json!({ "command": self.fill(command) }))
    }

    pub fn tool(&self, tool: &str, input: &Value) -> RunVerdict {
        decide_for_home(tool, input, &self.scratch, Some(&self.home))
    }

    /// Run every Bash row and fail once, listing every row that disagreed.
    #[track_caller]
    pub fn check<S: AsRef<str>>(&self, table: &str, rows: &[(S, Want)]) {
        let wrong = rows.iter().filter_map(|(row, want)| {
            let got = self.bash(row.as_ref());
            (!matches(*want, got))
                .then(|| format!("  {:?}\n      want {want:?}, got {got:?}", row.as_ref()))
        });
        report(table, rows.len(), wrong.collect());
    }

    /// The same for `(tool, input json, want)` rows of the read tools.
    #[track_caller]
    pub fn check_tools(&self, table: &str, rows: &[(&str, &str, Want)]) {
        let wrong = rows.iter().filter_map(|(tool, input, want)| {
            let text = self.fill(input);
            let value: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("the row {text:?} is not JSON: {e}"));
            let got = self.tool(tool, &value);
            (!matches(*want, got))
                .then(|| format!("  {tool} {input}\n      want {want:?}, got {got:?}"))
        });
        report(table, rows.len(), wrong.collect());
    }
}

#[track_caller]
fn report(table: &str, rows: usize, wrong: Vec<String>) {
    assert!(
        wrong.is_empty(),
        "{table}: {} of {rows} rows wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
