//! The PHI repository list is resolved in ONE place.
//!
//! `phi_repos_exempt` can take a built-in name off the list, so every layer that
//! enforces the list must get it from the same resolution (`resolve_phi_repos`,
//! reached through `PushConfig::resolved_phi_repos` and
//! `Config::satellite_setup`). A second copy of the built-in names, or a layer
//! that builds its own scope from a literal, would let an exemption apply in one
//! layer and not another: a repository half-exempted.
//!
//! This reads the daemon's own source (non-test code only) and pins:
//!
//! * the built-in list, `DEFAULT_PHI_REPOS`, is named in `src/config.rs` and
//!   nowhere else;
//! * `resolve_phi_repos` is called from `src/config.rs` and nowhere else;
//! * the only non-test code that builds a `PhiScope` is the satellite's
//!   forwarder, the primary's push detail and the primary's own decision gate
//!   (`Server::install_primary_decisions`), each handed a resolved list;
//! * the only non-test code that builds a `Forwarder` feeds it the satellite
//!   setup's resolved list.

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            // `*_tests.rs` files are declared `#[cfg(test)] mod ..;`: test code.
            && !path.file_name().is_some_and(|n| n.to_string_lossy().ends_with("_tests.rs"))
        {
            out.push(path);
        }
    }
}

/// Every `src/**/*.rs` as (path relative to `src/`, non-test code): comment
/// lines and `#[cfg(test)] mod ... { }` blocks removed.
fn non_test_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).unwrap();
            (rel, strip_tests_and_comments(&text))
        })
        .collect()
}

fn strip_tests_and_comments(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim() == "#[cfg(test)]" && line == line.trim_start() {
            let next = lines.get(i + 1).copied().unwrap_or("");
            if next.starts_with("mod ") || next.starts_with("pub mod ") {
                if next.trim_end().ends_with(';') {
                    i += 2;
                } else {
                    // A module closes with a lone `}` in column 0.
                    i += 2;
                    while i < lines.len() && lines[i] != "}" {
                        i += 1;
                    }
                    i += 1;
                }
                continue;
            }
        }
        if !line.trim_start().starts_with("//") {
            kept.push_str(line);
            kept.push('\n');
        }
        i += 1;
    }
    kept
}

/// The text between the parentheses of every `callee(` in `code`, whitespace
/// removed.
fn call_arguments(code: &str, callee: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find(callee) {
        let after = &rest[at + callee.len()..];
        let mut depth = 1;
        let mut end = after.len();
        for (i, c) in after.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        found.push(after[..end].split_whitespace().collect::<String>());
        rest = &after[end.min(after.len())..];
    }
    found
}

fn files_containing<'a>(sources: &'a [(String, String)], needle: &str) -> Vec<&'a str> {
    sources
        .iter()
        .filter(|(_, code)| code.contains(needle))
        .map(|(rel, _)| rel.as_str())
        .collect()
}

#[test]
fn the_scan_sees_the_daemons_source() {
    // A guard that scans nothing passes everything.
    let sources = non_test_sources();
    assert!(sources.len() > 50, "only {} files scanned", sources.len());
    assert!(
        files_containing(&sources, "DEFAULT_PHI_REPOS").contains(&"config.rs"),
        "the built-in list is defined in config.rs"
    );
    // Test code is out of scope, and so are comments.
    let stripped = strip_tests_and_comments(
        "// DEFAULT_PHI_REPOS\nfn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { PhiScope::new(v) }\n}\nfn b() {}\n",
    );
    assert_eq!(stripped, "fn a() {}\nfn b() {}\n");
}

#[test]
fn the_built_in_phi_list_is_named_in_config_rs_and_nowhere_else() {
    let sources = non_test_sources();
    assert_eq!(
        files_containing(&sources, "DEFAULT_PHI_REPOS"),
        ["config.rs"],
        "a second use of the built-in list is a second resolution: build the list with \
         `resolve_phi_repos` (via `PushConfig::resolved_phi_repos` or `Config::satellite_setup`)"
    );
}

#[test]
fn only_config_rs_calls_resolve_phi_repos() {
    let sources = non_test_sources();
    assert_eq!(
        files_containing(&sources, "resolve_phi_repos("),
        ["config.rs"],
        "other code asks the config for its resolved list; it does not resolve one itself"
    );
}

#[test]
fn a_phi_scope_is_built_only_by_the_satellite_forwarder_and_the_push_detail_from_a_resolved_list() {
    let sources = non_test_sources();
    assert_eq!(
        files_containing(&sources, "PhiScope::new("),
        [
            "data/perri_decisions/post.rs",
            "ipc/changes_device.rs",
            "ipc/device_sessions.rs",
            "ipc/glance.rs",
            "ipc/server.rs",
            "ipc/uplink.rs",
            "mcp/tools/pane_scope.rs",
            "mcp/tools/show_picture.rs",
            "push/detail.rs",
            "visuals/path_policy.rs"
        ],
        "a new place that builds a PhiScope must take its list from the config's resolution, \
         and be added here on purpose (`pane_scope.rs` judges an agent-authored pane's author \
         with the satellite's resolved list, `PaneWritePolicy::phi_repos`; `show_picture.rs` and \
         `visuals/path_policy.rs` judge a picture's focus and file with that same list, \
         `VisualPolicy::phi_repos`; `device_sessions.rs` leaves protected repositories out of the \
         projects a paired device may start a session in, with the satellite's resolved list; \
         `changes_device.rs` withholds protected repositories from the open PRs a paired device \
         is sent, with the satellite's resolved list or the primary's `[push]` one; `glance.rs` (`RepoRule`) judges a shared surface's repo names and Mother jobs with the \
         `[push]` list resolved by `PushConfig::resolved_phi_repos`; `server.rs` judges \
         the primary's own decisions with the primary's resolved `[push]` list; \
         `perri_decisions/post.rs` marks a Perri decision's protected repos with the \
         satellite's resolved list, else the resolved `[push]` list, handed in by nostromd)"
    );
    for (rel, code) in &sources {
        for arg in call_arguments(code, "PhiScope::new(") {
            let resolved = arg == "phi_repos" || arg.ends_with(".resolved_phi_repos()");
            assert!(
                resolved,
                "{rel}: PhiScope::new({arg}) is not a resolved list (`phi_repos` handed in by the \
                 forwarder's caller, or `<cfg>.resolved_phi_repos()`)"
            );
        }
    }
}

#[test]
fn the_satellite_forwarder_is_built_from_the_satellite_setups_resolved_list() {
    let sources = non_test_sources();
    assert_eq!(
        files_containing(&sources, "Forwarder::new("),
        ["ipc/uplink.rs"]
    );
    for (rel, code) in &sources {
        for arg in call_arguments(code, "Forwarder::new(") {
            assert!(
                arg.contains("setup.phi_repos"),
                "{rel}: Forwarder::new({arg}) does not take the setup's resolved PHI list"
            );
        }
    }
}
