//! Which pinned launcher, if any, is asking.
//!
//! From the requesting peer's pid the daemon walks up at most
//! [`MAX_ANCESTORS`] parents in one `ps` snapshot
//! ([`crate::approvals::guard::process_snapshot`]). A launcher matches an
//! ancestor when that process's argv names the launcher's absolute path as
//! `argv[0]`, or as the first non-option argument of `bash`, `sh` or `zsh`
//! (how a shebang script, or `bash <path>`, shows up). The file is then
//! hashed **now** and compared with the policy's pin.
//!
//! This is client identity, not a security boundary: a same-user process can
//! name any argv it likes. The person's click (production) and the policy's
//! read-only database user (staging) are what the access rests on.

use std::path::Path;

use super::policy::{file_sha256, LauncherEntry, Policy};
use crate::approvals::guard::ProcessTable;

/// How many parents above the peer are looked at.
pub const MAX_ANCESTORS: usize = 8;

/// The shells whose first non-option argument is a script path.
const SHELLS: [&str; 3] = ["bash", "sh", "zsh"];

/// Why no launcher vouches for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherRefusal {
    /// No pinned launcher in the ancestry allows this tunnel.
    NotSanctioned,
    /// A launcher that allows it is in the ancestry, but its file no longer
    /// hashes to the pin (or cannot be read).
    HashMismatch,
}

impl LauncherRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotSanctioned => "launcher_not_sanctioned",
            Self::HashMismatch => "launcher_hash_mismatch",
        }
    }
}

/// The argv strings of `pid` and up to [`MAX_ANCESTORS`] of its parents,
/// nearest first. Stops at pid 1, a loop or a pid the table lacks.
pub fn ancestry(table: &ProcessTable, pid: u32) -> Vec<(u32, String)> {
    let mut chain = Vec::new();
    let mut current = pid;
    for _ in 0..=MAX_ANCESTORS {
        let Some((p, ppid, args)) = table.iter().find(|(p, _, _)| *p == current) else {
            break;
        };
        chain.push((*p, args.clone()));
        if *ppid <= 1 || chain.iter().any(|(seen, _)| seen == ppid) {
            break;
        }
        current = *ppid;
    }
    chain
}

/// Does the command line `args` (as `ps` prints it: argv joined by spaces)
/// run the script at `path`?
pub fn argv_names(args: &str, path: &Path) -> bool {
    let path = path.to_string_lossy();
    if path.is_empty() || !path.starts_with('/') {
        return false;
    }
    if starts_with_word(args, &path) {
        return true;
    }
    // `bash [options] <path> …`, `/bin/sh <path>`, `/usr/bin/env bash` is
    // seen by ps as `bash <path>` already.
    let (first, mut rest) = split_word(args);
    let shell = first.rsplit('/').next().unwrap_or(first);
    if !SHELLS.contains(&shell) {
        return false;
    }
    loop {
        rest = rest.trim_start();
        if starts_with_word(rest, &path) {
            return true;
        }
        let (word, after) = split_word(rest);
        match word {
            "" => return false,
            "--" => {
                return starts_with_word(after.trim_start(), &path);
            }
            // `-o name` / `+o name` take a value.
            "-o" | "+o" | "-O" | "+O" => rest = split_word(after.trim_start()).1,
            // `-c` makes the first argument a command string, and `-s` a
            // positional parameter: neither is a script.
            w if w.starts_with('-') && !w.starts_with("--") && w.contains(['c', 's']) => {
                return false
            }
            w if w.starts_with('-') || w.starts_with('+') => rest = after,
            _ => return false,
        }
    }
}

/// `s` begins with `word`, followed by a space or nothing.
fn starts_with_word(s: &str, word: &str) -> bool {
    s.strip_prefix(word)
        .is_some_and(|after| after.is_empty() || after.starts_with(' '))
}

/// The first space-separated word and the rest.
fn split_word(s: &str) -> (&str, &str) {
    s.split_once(' ').unwrap_or((s, ""))
}

/// The launcher that vouches for a request for `tunnel_id` from a process
/// whose ancestry (nearest first) is `chain`: one pinned in `policy`, named
/// in the chain, allowed that tunnel, whose file hashes to its pin now.
pub fn sanctioned<'p>(
    policy: &'p Policy,
    tunnel_id: &str,
    chain: &[(u32, String)],
) -> Result<&'p LauncherEntry, LauncherRefusal> {
    let candidate = chain.iter().find_map(|(_, args)| {
        policy
            .launchers
            .iter()
            .find(|l| l.tunnels.iter().any(|t| t == tunnel_id) && argv_names(args, &l.path))
    });
    let launcher = candidate.ok_or(LauncherRefusal::NotSanctioned)?;
    match file_sha256(&launcher.path) {
        Ok(hash) if hash == launcher.sha256 => Ok(launcher),
        _ => Err(LauncherRefusal::HashMismatch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "/opt/example/launchers/staging-db.sh";

    #[test]
    fn a_script_run_by_a_shell_or_by_its_own_name_matches() {
        let path = Path::new(P);
        for args in [
            "/opt/example/launchers/staging-db.sh",
            "/opt/example/launchers/staging-db.sh read",
            "bash /opt/example/launchers/staging-db.sh",
            "/bin/bash /opt/example/launchers/staging-db.sh --flag",
            "/bin/zsh -x /opt/example/launchers/staging-db.sh",
            "sh -o pipefail /opt/example/launchers/staging-db.sh",
            "bash -- /opt/example/launchers/staging-db.sh",
        ] {
            assert!(argv_names(args, path), "{args}");
        }
    }

    #[test]
    fn a_mention_a_command_string_or_a_longer_path_does_not_match() {
        let path = Path::new(P);
        for args in [
            "bash -c /opt/example/launchers/staging-db.sh",
            "bash -lc /opt/example/launchers/staging-db.sh",
            "bash -s /opt/example/launchers/staging-db.sh",
            "python3 /opt/example/launchers/staging-db.sh",
            "/opt/example/launchers/staging-db.sh.bak",
            "bash /opt/example/launchers/staging-db.shx",
            "bash other.sh /opt/example/launchers/staging-db.sh",
            "vim /opt/example/launchers/staging-db.sh",
            "",
        ] {
            assert!(!argv_names(args, path), "{args}");
        }
        assert!(!argv_names("staging-db.sh", Path::new("staging-db.sh")));
    }

    #[test]
    fn the_ancestry_stops_after_eight_parents_and_at_a_loop() {
        let table: ProcessTable = (2..=20u32).map(|p| (p, p + 1, format!("p{p}"))).collect();
        let chain = ancestry(&table, 2);
        assert_eq!(chain.len(), MAX_ANCESTORS + 1);
        assert_eq!(chain[0].0, 2);
        let looped: ProcessTable = vec![(5, 6, "a".into()), (6, 5, "b".into())];
        assert_eq!(ancestry(&looped, 5).len(), 2);
        assert!(ancestry(&looped, 99).is_empty());
    }
}
