//! Source-text guards that span the Rust and Swift trees.
//!
//! These used to be Swift tests (`ActivityStreamModelDriftGuardTests`,
//! `StatusBarPostureWindowsTests.testNoSourceReferencesTheTmuxRateLimitsFile`,
//! `FocusActivityWiringTests` (two tests), `MotherQuotaGateFitnessTests`
//! (the Rust surfaces) and `SeqWireTests.testTheTopicTableMatchesTheDaemons`)
//! that read `src/**` from the Mac app's or NostromoKit's test target. A Swift
//! test that reads Rust sources forced every Rust change to run the Swift jobs
//! (~22 min of macOS runners). They live here now so `src/**` is skippable for
//! the Swift jobs (`scripts/ci_changes.py`); a Swift change still runs these,
//! because the Rust jobs run on every pull request except docs-only ones.
//!
//! Every guard is a function over a repo root, so the `bites_*` tests at the
//! bottom can point it at a small copy of the tree with one invariant broken
//! and prove the guard fails. A guard that cannot fail proves nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Every file under `dir` (recursively) with extension `ext`, sorted. Empty if `dir` is missing.
fn files_under(dir: &Path, ext: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, ext, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, ext, &mut out);
    out.sort();
    out
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// `text` without whole-line `//` comments (which includes `///` doc lines).
fn without_comment_lines(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// `MotherJobs` -> `mother_jobs` (serde's `rename_all = "snake_case"`).
fn snake_case(camel: &str) -> String {
    let mut out = String::new();
    for (i, ch) in camel.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// The body (between the outermost braces) of the first `needle` function in `text`.
fn body_of_function_starting_with<'a>(needle: &str, text: &'a str) -> Option<&'a str> {
    let start = text.find(needle)? + needle.len();
    let open = start + text[start..].find('{')?;
    let mut depth = 0usize;
    for (i, ch) in text[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open + 1..open + i]);
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 1. The client's activity retention caps equal the daemon's
//    (was ActivityStreamModelDriftGuardTests)
// ---------------------------------------------------------------------------

const ACTIVITY_MODEL_SWIFT: &str = "macOS/Nostromo/UI/ActivityStreamModel.swift";

fn swift_int_constant(swift: &str, name: &str) -> Result<usize, String> {
    let decl = Regex::new(&format!(
        r"(?m)static let {}\s*(?::\s*Int)?\s*=([^\n]*)$",
        regex::escape(name)
    ))
    .unwrap();
    let caps = decl.captures(swift).ok_or_else(|| {
        format!("could not find `static let {name} = <N>` in {ACTIVITY_MODEL_SWIFT}: did it get renamed or reshaped?")
    })?;
    // The Swift test compared the compiled value; this reads text, so the value must be a plain
    // decimal literal and nothing else (`2000 + 1`, `2000_0`, `2000 * 1` all change the value).
    let value = Regex::new(r"^\s*(\d+)\s*(?://.*)?$").unwrap();
    let rhs = &caps[1];
    let num = value.captures(rhs).ok_or_else(|| {
        format!(
            "`static let {name} =` in {ACTIVITY_MODEL_SWIFT} is not a plain integer literal \
             (found `={rhs}`): this test reads text and cannot evaluate it; update this test's parser"
        )
    })?;
    Ok(num[1].parse().unwrap())
}

/// Violations: the Swift client caps that differ from `(per_stream, total)`, the daemon's constants.
fn activity_cap_violations(
    root: &Path,
    per_stream: usize,
    total: usize,
) -> Result<Vec<String>, String> {
    let swift = fs::read_to_string(root.join(ACTIVITY_MODEL_SWIFT))
        .map_err(|e| format!("read {ACTIVITY_MODEL_SWIFT}: {e}"))?;
    let mut out = Vec::new();
    for (name, daemon, rust_name) in [
        ("maxEventsPerStream", per_stream, "MAX_EVENTS_PER_STREAM"),
        ("maxTotalEvents", total, "MAX_TOTAL_EVENTS"),
    ] {
        let client = swift_int_constant(&swift, name)?;
        if client != daemon {
            out.push(format!(
                "ActivityStreamModel.{name} ({client}) must equal src/activity/store.rs's {rust_name} ({daemon}). \
                 A client cap below the daemon's would silently discard part of a snapshot the daemon still \
                 considers current; a cap above it could never bind, since the daemon already trimmed first. \
                 Change both constants together, or diverge deliberately with a comment explaining why."
            ));
        }
    }
    Ok(out)
}

#[test]
fn client_retention_caps_match_the_daemons_constants_exactly() {
    use nostromo::activity::store::{MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS};
    let violations =
        activity_cap_violations(&repo_root(), MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS).unwrap();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---------------------------------------------------------------------------
// 2. Nothing references the tmux-era rate-limits cache file
//    (was StatusBarPostureWindowsTests.testNoSourceReferencesTheTmuxRateLimitsFile)
// ---------------------------------------------------------------------------

/// Built from two halves so this file never contains the needle itself.
fn rate_limits_needle() -> String {
    [".claude-rate", "-limits"].concat()
}

fn rate_limits_violations(
    root: &Path,
    min_swift: usize,
    min_rust: usize,
) -> Result<Vec<String>, String> {
    let needle = rate_limits_needle();
    let mut out = Vec::new();
    for (dir, ext, min) in [
        ("macOS/Nostromo", "swift", min_swift),
        ("src", "rs", min_rust),
    ] {
        let files = files_under(&root.join(dir), ext);
        if files.len() < min {
            return Err(format!(
                "the scan found {} .{ext} files under {dir}, expected at least {min}: has the tree moved?",
                files.len()
            ));
        }
        for file in files {
            if read(&file).contains(&needle) {
                out.push(format!("{} references {needle}", rel(root, &file)));
            }
        }
    }
    Ok(out)
}

#[test]
fn no_source_references_the_tmux_rate_limits_file() {
    let violations = rate_limits_violations(&repo_root(), 100, 100).unwrap();
    assert!(
        violations.is_empty(),
        "Nostromo must never read the tmux-era rate-limits cache file:\n{}",
        violations.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 3. The operator's seen marks are unreachable from the Rust side
//    (was FocusActivityWiringTests.testNoMcpToolIsAboutTheSeenMarks and
//    testTheRustSourcesNeverMentionTheDefaultsKey)
// ---------------------------------------------------------------------------

const FOCUS_SEEN_STORE_SWIFT: &str = "macOS/Nostromo/Data/FocusSeenStore.swift";

fn seen_marks_defaults_key(root: &Path) -> Result<String, String> {
    let swift = fs::read_to_string(root.join(FOCUS_SEEN_STORE_SWIFT))
        .map_err(|e| format!("read {FOCUS_SEEN_STORE_SWIFT}: {e}"))?;
    let re = Regex::new(r#"static let defaultsKey\s*=\s*"([^"]+)""#).unwrap();
    re.captures(&swift)
        .map(|c| c[1].to_string())
        .ok_or_else(|| {
            format!("could not find `static let defaultsKey = \"...\"` in {FOCUS_SEEN_STORE_SWIFT}")
        })
}

/// MCP tool files named for, or mentioning, the seen marks.
fn mcp_seen_marks_violations(root: &Path, min_files: usize) -> Result<Vec<String>, String> {
    let key = seen_marks_defaults_key(root)?;
    let files = files_under(&root.join("src/mcp"), "rs");
    if files.len() < min_files {
        return Err(format!(
            "the scan found {} MCP tool sources, expected at least {min_files}",
            files.len()
        ));
    }
    let mut out = Vec::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if name.contains("seen") || name.contains("unread") {
            out.push(format!("{name}: a tool about the seen marks"));
        }
        let text = read(&file);
        for word in [key.as_str(), "FocusSeenStore", "focus.activity.seen"] {
            if text.contains(word) {
                out.push(format!("{name} mentions {word}"));
            }
        }
    }
    Ok(out)
}

fn rust_defaults_key_violations(root: &Path, min_files: usize) -> Result<Vec<String>, String> {
    let key = seen_marks_defaults_key(root)?;
    let files = files_under(&root.join("src"), "rs");
    if files.len() < min_files {
        return Err(format!(
            "the scan found {} daemon sources, expected at least {min_files}",
            files.len()
        ));
    }
    Ok(files
        .into_iter()
        .filter(|f| read(f).contains(&key))
        .map(|f| {
            format!(
                "{} names the Mac's seen-marks defaults key: an agent or MCP tool must not be able to read or set it",
                rel(root, &f)
            )
        })
        .collect())
}

#[test]
fn no_mcp_tool_is_about_the_seen_marks() {
    let violations = mcp_seen_marks_violations(&repo_root(), 20).unwrap();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn the_rust_sources_never_mention_the_seen_marks_defaults_key() {
    let violations = rust_defaults_key_violations(&repo_root(), 20).unwrap();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---------------------------------------------------------------------------
// 4. Nothing an agent can drive on the Rust side mentions the quota gate
//    (was the src/mcp, src/bin/nostromo_mcp_bridge.rs and src/ipc surfaces of
//    MotherQuotaGateFitnessTests.testNoAgentFacingSurfaceMentionsTheQuotaGate;
//    the Swift test keeps app-control and bin/nostromo-app)
// ---------------------------------------------------------------------------

const QUOTA_GATE_RUST_SURFACES: [&str; 3] = [
    "src/mcp",                        // the MCP server's tools
    "src/bin/nostromo_mcp_bridge.rs", // the MCP bridge
    "src/ipc",                        // the daemon's IPC to the app
];

fn quota_gate_violations(root: &Path) -> Vec<String> {
    let pattern = Regex::new(r"(?i)quota[-_ ]?gate").unwrap();
    let mut out = Vec::new();
    for surface in QUOTA_GATE_RUST_SURFACES {
        let path = root.join(surface);
        let files = if path.is_dir() {
            files_under(&path, "rs")
        } else if path.is_file() {
            vec![path.clone()]
        } else {
            Vec::new()
        };
        assert!(
            !files.is_empty(),
            "the scan found no files under {surface}: has it moved?"
        );
        for file in files {
            if pattern.is_match(&without_comment_lines(&read(&file))) {
                out.push(format!(
                    "{} is reachable by an agent and must not mention the quota gate",
                    rel(root, &file)
                ));
            }
        }
    }
    out
}

#[test]
fn no_agent_facing_rust_surface_mentions_the_quota_gate() {
    let violations = quota_gate_violations(&repo_root());
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---------------------------------------------------------------------------
// 5. The Kit's seq topic table is the daemon's
//    (was SeqWireTests.testTheTopicTableMatchesTheDaemons)
// ---------------------------------------------------------------------------

const PROTOCOL_RS: &str = "src/ipc/protocol.rs";
const SEQ_WIRE_SWIFT: &str = "Shared/NostromoKit/Sources/NostromoKit/Wire/SeqWire.swift";

/// `ServerMsg::topic()` in the daemon, as wire type -> topic.
fn daemon_topic_table(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let rust = fs::read_to_string(root.join(PROTOCOL_RS))
        .map_err(|e| format!("read {PROTOCOL_RS}: {e}"))?;
    let enum_re = Regex::new(r"((?:#\[[^\n]*\]\n|///[^\n]*\n)*)pub enum ServerMsg ").unwrap();
    let attrs = enum_re
        .captures(&rust)
        .ok_or_else(|| {
            format!("the ServerMsg enum is gone from {PROTOCOL_RS}: update this test's parser")
        })?
        .get(1)
        .unwrap()
        .as_str();
    if !attrs.contains(r#"rename_all = "snake_case""#) {
        return Err(
            "ServerMsg's wire names are no longer snake_case of the variant: update snake_case()"
                .into(),
        );
    }
    let func = body_of_function_starting_with("pub fn topic(&self) -> Option<Topic>", &rust)
        .ok_or_else(|| {
            format!("ServerMsg::topic() was not found in {PROTOCOL_RS}: update this test's parser")
        })?;
    let code = without_comment_lines(func);
    let arm_re = Regex::new(
        r"((?:ServerMsg::\w+\s*(?:\{[^}]*\}|\([^)]*\))?\s*\|?\s*)+)=>\s*Some\(Topic::(\w+)\)",
    )
    .unwrap();
    let variant_re = Regex::new(r"ServerMsg::(\w+)").unwrap();
    let mut table = BTreeMap::new();
    for arm in arm_re.captures_iter(&code) {
        for variant in variant_re.captures_iter(&arm[1]) {
            if table
                .insert(snake_case(&variant[1]), snake_case(&arm[2]))
                .is_some()
            {
                return Err(format!(
                    "ServerMsg::{} appears in more than one arm of ServerMsg::topic()",
                    &variant[1]
                ));
            }
        }
    }
    if table.len() < 20 {
        return Err(format!(
            "parsed only {} arms of ServerMsg::topic(): update this test's parser",
            table.len()
        ));
    }
    Ok(table)
}

/// `SeqWire.topic(ofFrameType:)` in the Kit, as wire type -> topic: the string literals of each
/// `case "a", "b": return "topic"` of its `switch`.
fn kit_topic_table(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let swift = fs::read_to_string(root.join(SEQ_WIRE_SWIFT))
        .map_err(|e| format!("read {SEQ_WIRE_SWIFT}: {e}"))?;
    let func = body_of_function_starting_with("static func topic(ofFrameType", &swift)
        .ok_or("SeqWire.topic(ofFrameType:) was not found: update this test's parser")?;
    let code = without_comment_lines(func);
    let case_re = Regex::new(r#"case\s+((?:"[a-z_]+"\s*,?\s*)+):\s*return\s+"([a-z_]+)""#).unwrap();
    let literal_re = Regex::new(r#""([a-z_]+)""#).unwrap();
    let mut table = BTreeMap::new();
    for case in case_re.captures_iter(&code) {
        for ty in literal_re.captures_iter(&case[1]) {
            // A Swift `switch` takes the first matching arm; a map keeps the last. Refuse the ambiguity.
            if table
                .insert(ty[1].to_string(), case[2].to_string())
                .is_some()
            {
                return Err(format!(
                    "frame type {} appears in more than one case of SeqWire.topic(ofFrameType:)",
                    &ty[1]
                ));
            }
        }
    }
    if table.len() < 20 {
        return Err(format!(
            "found only {} frame types in SeqWire.topic(ofFrameType:): update this test's parser",
            table.len()
        ));
    }
    // The Swift test called the compiled function; this one reads its text, so the text must be
    // nothing but the table: a `switch` of `case ...: return "..."` arms and `default: return nil`.
    // An early `if type == "x" { return "y" }` or a computed arm would change behaviour without
    // changing the parsed table.
    let residue: String = case_re
        .replace_all(&code, "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if residue != "switchtype{default:returnnil}" {
        return Err(format!(
            "SeqWire.topic(ofFrameType:) is more than a table of `case \"...\": return \"...\"` arms \
             (left over after the arms: `{residue}`): update this test's parser"
        ));
    }
    Ok(table)
}

fn topic_table_violations(root: &Path) -> Result<Vec<String>, String> {
    let daemon = daemon_topic_table(root)?;
    let kit = kit_topic_table(root)?;
    let mut out = Vec::new();
    for (ty, topic) in &daemon {
        match kit.get(ty) {
            Some(k) if k == topic => {}
            other => out.push(format!(
                "the daemon puts {ty} in topic {topic}; the Kit says {}",
                other.map_or("nothing".to_string(), |k| k.clone())
            )),
        }
    }
    for (ty, topic) in &kit {
        if !daemon.contains_key(ty) {
            out.push(format!(
                "the Kit puts {ty} in topic {topic}, the daemon names no topic for it"
            ));
        }
    }
    if kit.contains_key("session_state") {
        out.push("a frame with no topic (session_state) must stay without one".into());
    }
    Ok(out)
}

#[test]
fn the_kits_topic_table_matches_the_daemons() {
    let violations = topic_table_violations(&repo_root()).unwrap();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---------------------------------------------------------------------------
// The keys a satellite's uplink keeps of a Mother job
// ---------------------------------------------------------------------------

const MOTHER_JOB_SWIFT: &str = "Shared/NostromoKit/Sources/NostromoKit/Wire/MotherJob.swift";
const MOTHER_CREW_WIRE_SWIFT: &str =
    "Shared/NostromoKit/Sources/NostromoKit/Mother/MotherCrewWire.swift";

/// The text between the `{` that ends `header` and its matching `}`.
fn swift_block_after<'a>(text: &'a str, header: &str, what: &str) -> Result<&'a str, String> {
    let mut starts = text.match_indices(header).map(|(i, _)| i + header.len());
    let start = starts
        .next()
        .ok_or_else(|| format!("{what}: no `{header}` found: update this test's parser"))?;
    if starts.next().is_some() {
        return Err(format!(
            "{what}: more than one `{header}`: update this test's parser"
        ));
    }
    let mut depth = 1usize;
    for (i, ch) in text[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(&text[start..start + i]);
                }
            }
            _ => {}
        }
    }
    Err(format!("{what}: `{header}` is never closed"))
}

/// The raw values of a Swift `enum ...: String, CodingKey` body: a case's
/// `= "..."` string, else its name; several cases may share a line.
fn swift_coding_key_values(body: &str, what: &str) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for line in body.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some(cases) = line.strip_prefix("case ") else {
            return Err(format!(
                "{what}: `{line}` is not a `case` line: update this test's parser"
            ));
        };
        for item in cases.split(',') {
            let item = item.trim();
            let value = match item.split_once('=') {
                Some((_, raw)) => {
                    let raw = raw.trim();
                    raw.strip_prefix('"')
                        .and_then(|r| r.strip_suffix('"'))
                        .ok_or_else(|| {
                            format!("{what}: `{item}` has a raw value that is not a plain string")
                        })?
                        .to_string()
                }
                None => item.to_string(),
            };
            if value.is_empty() || !value.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Err(format!("{what}: `{item}` did not parse as a case"));
            }
            out.insert(value);
        }
    }
    if out.is_empty() {
        return Err(format!("{what}: no cases found: update this test's parser"));
    }
    Ok(out)
}

/// What the Swift decoders of a job read: `MotherJob.CodingKeys`, then
/// `MotherCrewState.Keys` (the crew keys sit flat in the job), plus the two keys
/// the Mac app reads on its own (`id`, `nostromo`).
fn swift_job_keys(root: &Path) -> Result<BTreeSet<String>, String> {
    let job = read(&root.join(MOTHER_JOB_SWIFT));
    let job_keys = swift_coding_key_values(
        swift_block_after(
            &job,
            "enum CodingKeys: String, CodingKey {",
            "MotherJob.swift",
        )?,
        "MotherJob.CodingKeys",
    )?;
    let crew = read(&root.join(MOTHER_CREW_WIRE_SWIFT));
    let after_struct = crew.find("public struct MotherCrewState").ok_or(
        "MotherCrewWire.swift: no `public struct MotherCrewState`: update this test's parser",
    )?;
    let crew_keys = swift_coding_key_values(
        swift_block_after(
            &crew[after_struct..],
            "enum Keys: String, CodingKey {",
            "MotherCrewWire.swift (MotherCrewState)",
        )?,
        "MotherCrewState.Keys",
    )?;
    let mut all: BTreeSet<String> = job_keys.union(&crew_keys).cloned().collect();
    all.insert("id".into());
    all.insert("nostromo".into());
    Ok(all)
}

/// Differences between what the clients decode and what the satellite's uplink
/// keeps of a job (`KEPT_JOB_KEYS`).
fn kept_job_keys_violations(root: &Path) -> Result<Vec<String>, String> {
    let swift = swift_job_keys(root)?;
    let kept: BTreeSet<String> = nostromo::ipc::uplink_jobs_cap::KEPT_JOB_KEYS
        .iter()
        .map(|k| k.to_string())
        .collect();
    let mut out = Vec::new();
    for k in swift.difference(&kept) {
        out.push(format!(
            "a client reads the job key `{k}`, which the uplink strips (add it to KEPT_JOB_KEYS)"
        ));
    }
    for k in kept.difference(&swift) {
        out.push(format!(
            "KEPT_JOB_KEYS keeps `{k}`, which no client reads (remove it, or the Swift decoder lost it)"
        ));
    }
    Ok(out)
}

#[test]
fn the_uplink_keeps_exactly_the_job_keys_the_clients_decode() {
    let violations = kept_job_keys_violations(&repo_root()).unwrap();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---------------------------------------------------------------------------
// Bites: each guard fails on a small tree with its invariant broken.
// ---------------------------------------------------------------------------

/// A copy of exactly the files the guards read, in a temp dir, so a test can break one thing.
fn minimal_tree() -> tempfile::TempDir {
    let real = repo_root();
    let dir = tempfile::tempdir().unwrap();
    let copy = |relative: &str| {
        let to = dir.path().join(relative);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(real.join(relative), to).unwrap();
    };
    for f in [
        ACTIVITY_MODEL_SWIFT,
        FOCUS_SEEN_STORE_SWIFT,
        PROTOCOL_RS,
        SEQ_WIRE_SWIFT,
        MOTHER_JOB_SWIFT,
        MOTHER_CREW_WIRE_SWIFT,
        "src/bin/nostromo_mcp_bridge.rs",
    ] {
        copy(f);
    }
    // One Rust tool file stands in for src/mcp; another for the rest of src/ipc.
    fs::create_dir_all(dir.path().join("src/mcp")).unwrap();
    fs::write(dir.path().join("src/mcp/tool.rs"), "pub fn tool() {}\n").unwrap();
    fs::create_dir_all(dir.path().join("macOS/Nostromo")).unwrap();
    fs::write(
        dir.path().join("macOS/Nostromo/App.swift"),
        "final class App {}\n",
    )
    .unwrap();
    dir
}

fn edit(root: &Path, relative: &str, from: &str, to: &str) {
    let path = root.join(relative);
    let text = read(&path);
    assert!(text.contains(from), "{relative} has no `{from}` to mutate");
    fs::write(path, text.replacen(from, to, 1)).unwrap();
}

#[test]
fn bites_the_unmutated_minimal_tree_is_clean() {
    use nostromo::activity::store::{MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS};
    let tree = minimal_tree();
    let root = tree.path();
    assert!(
        activity_cap_violations(root, MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS)
            .unwrap()
            .is_empty()
    );
    assert!(rate_limits_violations(root, 1, 1).unwrap().is_empty());
    assert!(mcp_seen_marks_violations(root, 1).unwrap().is_empty());
    assert!(rust_defaults_key_violations(root, 1).unwrap().is_empty());
    assert!(quota_gate_violations(root).is_empty());
    assert!(topic_table_violations(root).unwrap().is_empty());
    assert!(kept_job_keys_violations(root).unwrap().is_empty());
}

#[test]
fn bites_a_diverging_activity_cap_is_reported_for_each_constant() {
    use nostromo::activity::store::{MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS};
    for (name, from) in [
        ("maxEventsPerStream", "= 200"),
        ("maxTotalEvents", "= 2000"),
    ] {
        let tree = minimal_tree();
        let swift = read(&tree.path().join(ACTIVITY_MODEL_SWIFT));
        let line = swift
            .lines()
            .find(|l| l.contains(&format!("static let {name}")))
            .unwrap()
            .to_string();
        edit(
            tree.path(),
            ACTIVITY_MODEL_SWIFT,
            &line,
            &line.replace(from, "= 7"),
        );
        let violations =
            activity_cap_violations(tree.path(), MAX_EVENTS_PER_STREAM, MAX_TOTAL_EVENTS).unwrap();
        assert_eq!(violations.len(), 1, "{name}: {violations:?}");
        assert!(violations[0].contains(name));
    }
}

#[test]
fn bites_a_computed_activity_cap_is_an_error_not_a_pass() {
    for value in ["2000 + 1", "2000_0", "2000 * 1", "2001"] {
        let tree = minimal_tree();
        edit(
            tree.path(),
            ACTIVITY_MODEL_SWIFT,
            "static let maxTotalEvents = 2000",
            &format!("static let maxTotalEvents = {value}"),
        );
        let result = activity_cap_violations(tree.path(), 200, 2000);
        assert!(
            result.is_err() || !result.unwrap().is_empty(),
            "{value} passed"
        );
    }
    // A trailing comment after a plain literal is fine.
    let tree = minimal_tree();
    edit(
        tree.path(),
        ACTIVITY_MODEL_SWIFT,
        "static let maxTotalEvents = 2000",
        "static let maxTotalEvents = 2000 // keep in sync",
    );
    assert!(activity_cap_violations(tree.path(), 200, 2000)
        .unwrap()
        .is_empty());
}

#[test]
fn bites_a_duplicate_topic_arm_is_an_error_not_a_pass() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "case \"perri_state\":         return \"perri\"",
        "case \"perri_state\":         return \"fred\"\n        case \"perri_state\":         return \"perri\"",
    );
    assert!(topic_table_violations(tree.path()).is_err());
    // And with the duplicate above the real arm, as in a first-match-wins `switch`.
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "case \"perri_state\":         return \"perri\"",
        "case \"perri_state\": return \"fred\"\n        case \"perri_state\":         return \"perri\"",
    );
    assert!(topic_table_violations(tree.path()).is_err());
}

#[test]
fn bites_a_renamed_activity_cap_is_an_error_not_a_pass() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        ACTIVITY_MODEL_SWIFT,
        "static let maxTotalEvents",
        "static let maxTotal",
    );
    assert!(activity_cap_violations(tree.path(), 200, 2000).is_err());
}

#[test]
fn bites_the_rate_limits_file_in_a_swift_or_a_rust_source_is_reported() {
    let needle = rate_limits_needle();
    for relative in ["macOS/Nostromo/App.swift", "src/mcp/tool.rs"] {
        let tree = minimal_tree();
        let path = tree.path().join(relative);
        let mut text = read(&path);
        text.push_str(&format!("// reads {needle}\n"));
        fs::write(&path, text).unwrap();
        let violations = rate_limits_violations(tree.path(), 1, 1).unwrap();
        assert_eq!(violations.len(), 1, "{relative}: {violations:?}");
        assert!(violations[0].contains(relative));
    }
}

#[test]
fn bites_the_rate_limits_scan_is_an_error_when_it_finds_fewer_sources_than_the_floor() {
    // The minimal tree has 3 Swift and a handful of Rust files: a floor above that is an error,
    // not a pass, so a moved or emptied tree cannot make the scan vacuous.
    let tree = minimal_tree();
    assert!(rate_limits_violations(tree.path(), 100, 1).is_err());
    assert!(rate_limits_violations(tree.path(), 1, 100).is_err());
    fs::remove_dir_all(tree.path().join("src")).unwrap();
    assert!(rate_limits_violations(tree.path(), 1, 1).is_err());
}

#[test]
fn bites_a_seen_marks_tool_by_name_or_by_content_is_reported() {
    let tree = minimal_tree();
    fs::write(
        tree.path().join("src/mcp/unread_counts.rs"),
        "pub fn f() {}\n",
    )
    .unwrap();
    let violations = mcp_seen_marks_violations(tree.path(), 1).unwrap();
    assert_eq!(violations.len(), 1, "{violations:?}");

    let tree = minimal_tree();
    for word in [
        "FocusSeenStore",
        "focus.activity.seen",
        "nostromo.focus.activity.seen",
    ] {
        fs::write(tree.path().join("src/mcp/tool.rs"), format!("// {word}\n")).unwrap();
        assert!(
            !mcp_seen_marks_violations(tree.path(), 1)
                .unwrap()
                .is_empty(),
            "{word} must be reported"
        );
    }
}

#[test]
fn bites_the_defaults_key_anywhere_in_the_rust_sources_is_reported() {
    let tree = minimal_tree();
    let key = seen_marks_defaults_key(tree.path()).unwrap();
    fs::write(
        tree.path().join("src/bin/nostromo_mcp_bridge.rs"),
        format!("const K: &str = \"{key}\";\n"),
    )
    .unwrap();
    let violations = rust_defaults_key_violations(tree.path(), 1).unwrap();
    assert_eq!(violations.len(), 1, "{violations:?}");
}

#[test]
fn bites_a_changed_defaults_key_is_followed_not_ignored() {
    // The key is read from the Swift source, so renaming it cannot leave a stale literal behind.
    let tree = minimal_tree();
    edit(
        tree.path(),
        FOCUS_SEEN_STORE_SWIFT,
        "nostromo.focus.activity.seen",
        "nostromo.renamed.seen",
    );
    fs::write(
        tree.path().join("src/mcp/tool.rs"),
        "const K: &str = \"nostromo.renamed.seen\";\n",
    )
    .unwrap();
    assert!(!mcp_seen_marks_violations(tree.path(), 1)
        .unwrap()
        .is_empty());
    assert!(!rust_defaults_key_violations(tree.path(), 1)
        .unwrap()
        .is_empty());
}

#[test]
fn bites_the_quota_gate_in_any_rust_agent_surface_is_reported() {
    for (relative, text) in [
        ("src/mcp/tool.rs", "fn quota_gate() {}\n"),
        (
            "src/bin/nostromo_mcp_bridge.rs",
            "fn f() { let _ = \"quota-gate\"; }\n",
        ),
        ("src/ipc/protocol.rs", "enum E { QuotaGate }\n"),
        ("src/mcp/tool.rs", "fn f() { let _ = \"Quota Gate\"; }\n"),
    ] {
        let tree = minimal_tree();
        let path = tree.path().join(relative);
        let mut body = if relative == "src/ipc/protocol.rs" {
            String::new()
        } else {
            read(&path)
        };
        body.push_str(text);
        fs::write(&path, body).unwrap();
        let violations = quota_gate_violations(tree.path());
        assert_eq!(violations.len(), 1, "{relative} / {text}: {violations:?}");
    }
}

#[test]
fn bites_a_quota_gate_mention_in_a_comment_line_is_not_a_reference() {
    // Same as the Swift test: whole-line comments are dropped before scanning.
    let tree = minimal_tree();
    fs::write(
        tree.path().join("src/mcp/tool.rs"),
        "// the quota gate is Swift-only\n",
    )
    .unwrap();
    assert!(quota_gate_violations(tree.path()).is_empty());
}

#[test]
fn bites_a_topic_moved_in_the_daemon_or_in_the_kit_is_reported() {
    // Daemon side: PerriState moves from Topic::Perri to Topic::Fred.
    let tree = minimal_tree();
    edit(
        tree.path(),
        PROTOCOL_RS,
        "ServerMsg::PerriState { .. } => Some(Topic::Perri)",
        "ServerMsg::PerriState { .. } => Some(Topic::Fred)",
    );
    let violations = topic_table_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("perri_state")),
        "{violations:?}"
    );

    // Kit side: perri_state moves to the fred topic.
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "case \"perri_state\":         return \"perri\"",
        "case \"perri_state\":         return \"fred\"",
    );
    let violations = topic_table_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("perri_state")),
        "{violations:?}"
    );
}

#[test]
fn bites_a_frame_type_only_one_side_knows_is_reported() {
    // Kit has a type the daemon does not.
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "case \"perri_state\":         return \"perri\"",
        "case \"perri_state\":         return \"perri\"\n        case \"invented_frame\":      return \"perri\"",
    );
    let violations = topic_table_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("invented_frame")),
        "{violations:?}"
    );

    // Daemon has a type the Kit lost.
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "case \"perri_state\":         return \"perri\"\n",
        "",
    );
    let violations = topic_table_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("perri_state")),
        "{violations:?}"
    );
}

#[test]
fn bites_behaviour_hidden_outside_the_kits_case_table_is_an_error_not_a_pass() {
    // An early return before the switch changes what the function answers without changing any `case` arm.
    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "static func topic(ofFrameType type: String) -> String? {\n",
        "static func topic(ofFrameType type: String) -> String? {\n        if type == \"perri_state\" { return \"fred\" }\n",
    );
    assert!(topic_table_violations(tree.path()).is_err());
}

#[test]
fn bites_a_reshaped_topic_function_is_an_error_not_a_pass() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        PROTOCOL_RS,
        "pub fn topic(&self) -> Option<Topic>",
        "pub fn topic_of(&self) -> Option<Topic>",
    );
    assert!(topic_table_violations(tree.path()).is_err());

    let tree = minimal_tree();
    edit(
        tree.path(),
        SEQ_WIRE_SWIFT,
        "static func topic(ofFrameType",
        "static func topicOf(ofFrameType",
    );
    assert!(topic_table_violations(tree.path()).is_err());
}

#[test]
fn bites_a_job_key_a_client_decodes_that_the_uplink_strips_is_reported() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        MOTHER_JOB_SWIFT,
        "case pausedReason = \"paused_reason\"",
        "case pausedReason = \"paused_reason\"\n        case brandNew = \"brand_new_key\"",
    );
    let violations = kept_job_keys_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("brand_new_key")),
        "{violations:?}"
    );

    let tree = minimal_tree();
    edit(
        tree.path(),
        MOTHER_CREW_WIRE_SWIFT,
        "case activity, gates, decision, attention, progress",
        "case activity, gates, decision, attention, progress, freshCrewKey",
    );
    let violations = kept_job_keys_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("freshCrewKey")),
        "{violations:?}"
    );
}

#[test]
fn bites_a_kept_key_no_client_decodes_any_more_is_reported() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        MOTHER_JOB_SWIFT,
        "case pausedReason = \"paused_reason\"\n",
        "",
    );
    let violations = kept_job_keys_violations(tree.path()).unwrap();
    assert!(
        violations.iter().any(|v| v.contains("paused_reason")),
        "{violations:?}"
    );
}

#[test]
fn bites_reshaped_swift_key_enums_are_an_error_not_a_pass() {
    let tree = minimal_tree();
    edit(
        tree.path(),
        MOTHER_JOB_SWIFT,
        "enum CodingKeys: String, CodingKey {",
        "enum WireKeys: String, CodingKey {",
    );
    assert!(kept_job_keys_violations(tree.path()).is_err());

    let tree = minimal_tree();
    edit(
        tree.path(),
        MOTHER_CREW_WIRE_SWIFT,
        "enum Keys: String, CodingKey {\n        case crew\n",
        "enum Keys: String, CodingKey {\n        static let crew = 1\n",
    );
    assert!(kept_job_keys_violations(tree.path()).is_err());
}
