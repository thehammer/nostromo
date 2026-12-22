//! Lambert slice L1: node files.
//!
//! Behavioural coverage for reading, validating and safely rewriting the YAML
//! front matter of Lambert node files (`docs/prds/<root>.md` and friends),
//! plus the history log and the Central-time clock helpers.
//!
//! Acceptance criteria covered, by section below:
//!
//! * L1-1  validation reports every fault in one pass
//! * L1-2  valid files parse (dates, RFC 3339 stamps, both blocked_reason shapes)
//! * L1-3  cross-field rules (blocked_reason, roots-only keys, task requirements)
//! * L1-4  locating the front matter block (exact byte offsets, LF and CRLF)
//! * L1-5  an unedited front matter renders byte-identical
//! * L1-6  edits touch only the edited key; the body is never touched
//! * L1-7  trailing comments survive, new keys go last, quoting, CRLF output
//! * L1-8  stale reads are refused; no-op edits do not touch the file
//! * L1-9  change sets are all-or-nothing
//! * L1-10 prepending front matter and creating node files
//! * L1-11 the history log
//! * L1-12 Central-time dates
//!
//! Every test that writes works on a temp copy of a fixture. Fixtures live in
//! `tests/fixtures/lambert/files/`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use tempfile::TempDir;

use nostromo::lambert::clock::{rfc3339_central, today_central, Clock, FixedClock, SystemClock};
use nostromo::lambert::editor::{FrontMatterText, YamlOut};
use nostromo::lambert::history::{HistoryEntry, HistoryLog};
use nostromo::lambert::schema::{
    BlockedReason, ConflictKind, FramerMode, Grain, Node, Priority, ResolutionKind, Stamp, Status,
};
use nostromo::lambert::validate::{parse, split, FieldProblem, ProblemCode, Split};
use nostromo::lambert::write::{
    apply_changeset, apply_changeset_with_rename, create_node_file, prepend_front_matter,
    rewrite_front_matter, sha256_hex, Changeset, FileOp, KeyEdit, WriteError, WriteOutcome,
};

// ── helpers ──────────────────────────────────────────────────────────────────

const VALID_FIXTURES: &[&str] = &[
    "root.md",
    "child-task.md",
    "goal-nested.md",
    "comments-unknown.md",
];

const FIXTURES_WITH_FRONT_MATTER: &[&str] = &[
    "root.md",
    "child-task.md",
    "goal-nested.md",
    "comments-unknown.md",
    "four-fault.md",
    "operator-no-reason.md",
];

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lambert/files")
        .join(name)
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

/// Same content with every `\n` turned into `\r\n`. Generated rather than
/// stored so git can never normalise it away.
fn crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 20);
    for &b in bytes {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

fn has_bare_lf(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
}

/// A fresh temp dir holding one copy of a fixture under its own name.
fn temp_copy(name: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, fixture_bytes(name)).unwrap();
    (dir, path)
}

/// Put another copy of a fixture into an existing temp dir under `as_name`.
fn copy_into(dir: &Path, fixture: &str, as_name: &str) -> PathBuf {
    let path = dir.join(as_name);
    fs::write(&path, fixture_bytes(fixture)).unwrap();
    path
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Unwrap an `Ok` without requiring `Debug` on the error type.
fn ok<T, E>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(_) => panic!("{what}: expected Ok, got Err"),
    }
}

/// Unwrap an `Err` without requiring `Debug` on the success type.
fn err<T, E>(r: Result<T, E>, what: &str) -> E {
    match r {
        Ok(_) => panic!("{what}: expected Err, got Ok"),
        Err(e) => e,
    }
}

fn kind(e: &WriteError) -> &'static str {
    match e {
        WriteError::Conflict { .. } => "Conflict",
        WriteError::Exists { .. } => "Exists",
        WriteError::NoFrontMatter { .. } => "NoFrontMatter",
        WriteError::Unclosed { .. } => "Unclosed",
        WriteError::Io { .. } => "Io",
    }
}

fn block(bytes: &[u8]) -> (usize, usize, usize) {
    match split(bytes) {
        Split::Block {
            fm_start,
            fm_end,
            body_start,
        } => (fm_start, fm_end, body_start),
        Split::NoFrontMatter => panic!("expected a front matter block, got NoFrontMatter"),
        Split::Unclosed => panic!("expected a front matter block, got Unclosed"),
    }
}

/// The front matter text (without the `---` fences), as `parse` and
/// `FrontMatterText::new` take it.
fn front_matter(bytes: &[u8]) -> String {
    let (start, end, _) = block(bytes);
    String::from_utf8(bytes[start..end].to_vec()).unwrap()
}

fn describe(problems: &[FieldProblem]) -> String {
    problems
        .iter()
        .map(|p| format!("{} [{:?}] {}", p.field, p.code, p.detail))
        .collect::<Vec<_>>()
        .join("; ")
}

fn parse_ok(yaml: &str) -> Node {
    match parse(yaml) {
        Ok(node) => node,
        Err(problems) => panic!("expected a valid node, got: {}", describe(&problems)),
    }
}

fn parse_err(yaml: &str) -> Vec<FieldProblem> {
    match parse(yaml) {
        Ok(_) => panic!("expected problems, but the front matter parsed:\n{yaml}"),
        Err(problems) => problems,
    }
}

fn has_problem(problems: &[FieldProblem], field: &str, code: ProblemCode) -> bool {
    problems.iter().any(|p| p.field == field && p.code == code)
}

/// `field` itself or an element/child of it (`tags`, `tags[0]`, `tags.0`).
fn has_problem_under(problems: &[FieldProblem], field: &str, code: ProblemCode) -> bool {
    problems.iter().any(|p| {
        p.code == code
            && (p.field == field
                || p.field.starts_with(&format!("{field}["))
                || p.field.starts_with(&format!("{field}.")))
    })
}

fn assert_problem(yaml: &str, field: &str, code: ProblemCode) {
    let problems = parse_err(yaml);
    assert!(
        has_problem(&problems, field, code),
        "expected {field} [{code:?}], got: {}",
        describe(&problems)
    );
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn s(text: &str) -> YamlOut {
    YamlOut::Str(text.to_string())
}

fn list(items: &[&str]) -> YamlOut {
    YamlOut::List(items.iter().map(|i| s(i)).collect())
}

fn map(entries: Vec<(&str, YamlOut)>) -> YamlOut {
    YamlOut::Map(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

/// A minimal valid task, with the knobs the cross-field tests turn.
fn task_yaml(status: &str, committed_at: &str, extra: &str) -> String {
    format!(
        "node_id: demo.step\n\
         title: Step\n\
         grain: task\n\
         status: {status}\n\
         parent_id: demo\n\
         approach:\n  summary: Do the thing.\n  committed_at: {committed_at}\n\
         done_when: It works.\n\
         created: 2026-12-21\n\
         updated: 2026-12-21\n\
         {extra}"
    )
}

/// A minimal valid root goal.
fn root_yaml(extra: &str) -> String {
    format!(
        "node_id: demo\n\
         title: Demo\n\
         grain: goal\n\
         status: framing\n\
         parent_id: null\n\
         created: 2026-12-21\n\
         updated: 2026-12-21\n\
         {extra}"
    )
}

const QUESTION_REASON: &str = "blocked_reason:\n\
  \x20 question_id: q-1\n\
  \x20 what: Which transport carries the pairing code?\n\
  \x20 context: The device channel exists; a side channel would be new surface.\n\
  \x20 options:\n\
  \x20   - label: Device channel\n\
  \x20     summary: Reuse what is there.\n\
  \x20   - label: Side channel\n\
  \x20     summary: Build a new transport.\n\
  \x20 escalated_from: demo.other\n\
  \x20 escalated_at: 2026-12-21\n";

// ── L1-1: every fault in one pass ────────────────────────────────────────────

#[test]
fn l1_1_a_file_with_several_faults_reports_all_of_them_at_once() {
    let bytes = fixture_bytes("four-fault.md");
    let problems = parse_err(&front_matter(&bytes));

    assert!(
        has_problem(&problems, "status", ProblemCode::InvalidValue),
        "status: {}",
        describe(&problems)
    );
    assert!(
        has_problem(&problems, "title", ProblemCode::MissingField),
        "title: {}",
        describe(&problems)
    );
    assert!(
        has_problem(&problems, "done_when", ProblemCode::MissingField),
        "done_when: {}",
        describe(&problems)
    );
    assert!(
        has_problem_under(&problems, "tags", ProblemCode::InvalidValue),
        "tags: {}",
        describe(&problems)
    );
    assert!(problems.len() >= 4, "{}", describe(&problems));
}

#[test]
fn l1_1_every_reported_problem_explains_itself() {
    let bytes = fixture_bytes("four-fault.md");
    for p in parse_err(&front_matter(&bytes)) {
        assert!(!p.field.is_empty(), "a problem with no field name");
        assert!(!p.detail.trim().is_empty(), "{} has no detail", p.field);
    }
}

#[test]
fn l1_1_superseded_is_not_a_status() {
    let yaml = root_yaml("").replace("status: framing", "status: superseded");
    assert_problem(&yaml, "status", ProblemCode::InvalidValue);
}

// ── L1-2: valid files parse ──────────────────────────────────────────────────

#[test]
fn l1_2_every_valid_fixture_parses_in_both_line_endings() {
    for name in VALID_FIXTURES {
        let lf = fixture_bytes(name);
        let from_lf = parse_ok(&front_matter(&lf));
        let from_crlf = parse_ok(&front_matter(&crlf(&lf)));
        assert_eq!(from_lf.node_id, from_crlf.node_id, "{name}");
        assert_eq!(from_lf.title, from_crlf.title, "{name}");
    }
}

#[test]
fn l1_2_a_valid_root_parses() {
    let node = parse_ok(&front_matter(&fixture_bytes("root.md")));
    assert_eq!(node.node_id, "apple-watch");
    assert_eq!(node.title, "Apple Watch companion");
    assert!(matches!(node.grain, Grain::Goal));
    assert!(matches!(node.status, Status::Framing));
    assert!(node.parent_id.is_none());
    assert!(matches!(node.priority, Some(Priority::High)));
    assert_eq!(node.tags, vec!["ios", "devices"]);
    assert_eq!(node.created, d(2026, 12, 21));
    assert_eq!(node.updated, d(2026, 12, 21));
    assert!(node.approach.is_none());
    assert!(node.done_when.is_none());
    assert!(node.after.is_empty());
}

#[test]
fn l1_2_a_valid_child_task_parses_with_its_approach() {
    let node = parse_ok(&front_matter(&fixture_bytes("child-task.md")));
    assert_eq!(node.node_id, "apple-watch.pair-through-phone");
    assert!(matches!(node.grain, Grain::Task));
    assert!(matches!(node.status, Status::Ready));
    assert_eq!(node.parent_id.as_deref(), Some("apple-watch"));
    assert_eq!(node.after, vec!["apple-watch.watch-signing-key"]);
    assert!(node.blocked_on.is_empty());
    assert!(node.priority.is_none());
    assert!(node.tags.is_empty());
    assert_eq!(
        node.done_when.as_deref(),
        Some("A watch shows \"Paired\" within 10 s of the operator approving it on the phone.")
    );

    let approach = node.approach.expect("a task carries its approach");
    assert_eq!(
        approach.summary,
        "Phone relays the pairing code over the existing device channel; no new transport."
    );
    assert_eq!(
        approach.commits_to,
        vec!["The watch never talks to the daemon directly during pairing."]
    );
    assert_eq!(
        approach.touches,
        vec!["src/devices/pairing.rs", "src/devices/pairing_tests.rs"]
    );
    assert_eq!(
        approach.constraints_read,
        vec!["apple-watch.watch-signing-key", "apple-watch"]
    );
    let interfaces = approach.interfaces.expect("interfaces present");
    assert_eq!(interfaces.changes, vec!["DevicePairingRequest"]);
    assert_eq!(interfaces.uses, vec!["DeviceChannel"]);
    match approach.committed_at {
        Some(Stamp::Date(date)) => assert_eq!(date, d(2026, 12, 21)),
        _ => panic!("committed_at: 2026-12-21 should parse as a plain date"),
    }
}

#[test]
fn l1_2_a_goal_with_nested_approach_and_block_style_resolution_parses() {
    let node = parse_ok(&front_matter(&fixture_bytes("goal-nested.md")));
    assert!(matches!(node.grain, Grain::Goal));
    assert!(matches!(node.status, Status::InProgress));
    assert!(matches!(node.framer_mode, Some(FramerMode::PickAndRecord)));
    assert_eq!(
        node.conflicts_with,
        vec![
            "apple-watch.watch-settings-sync",
            "apple-watch.watch-complications"
        ]
    );

    let approach = node.approach.expect("approach present");
    let expected = DateTime::parse_from_rfc3339("2026-12-21T09:30:00-06:00").unwrap();
    match approach.committed_at {
        Some(Stamp::At(at)) => assert_eq!(at, expected),
        _ => panic!("an RFC 3339 committed_at should parse as a timestamp"),
    }
    assert_eq!(approach.pick_reason.len(), 1);
    assert_eq!(
        approach.pick_reason[0].question,
        "Which transport carries the pairing code?"
    );
    assert_eq!(approach.pick_reason[0].chose, "the existing device channel");

    assert_eq!(node.resolution.len(), 2);
    let first = &node.resolution[0];
    assert_eq!(first.with, "apple-watch.watch-settings-sync");
    assert!(matches!(first.kind, ResolutionKind::Reorder));
    assert!(matches!(first.conflict, ConflictKind::File));
    assert!(matches!(first.at, Stamp::Date(date) if date == d(2026, 12, 21)));
    assert_eq!(first.first.as_deref(), Some("apple-watch.pairing"));
    let second = &node.resolution[1];
    assert!(matches!(second.kind, ResolutionKind::Accept));
    assert!(matches!(second.conflict, ConflictKind::Semantic));
    assert_eq!(
        second.reason.as_deref(),
        Some("the operator accepted the overlap")
    );

    let lineage = node.lineage.expect("lineage present");
    assert_eq!(lineage.session_id, "frmr-20261221-apple-watch-a3f2");
    assert_eq!(lineage.event_index, 47);
    assert_eq!(lineage.epoch, 1);
}

#[test]
fn l1_2_comments_and_unknown_keys_are_ignored_on_read() {
    let node = parse_ok(&front_matter(&fixture_bytes("comments-unknown.md")));
    assert_eq!(node.node_id, "apple-watch.watch-settings-sync");
    assert!(matches!(node.status, Status::Ready));
    assert_eq!(
        node.approach.expect("approach").summary,
        "Settings sync rides the paired channel."
    );
}

#[test]
fn l1_2_committed_at_accepts_a_date_and_an_rfc3339_timestamp() {
    let node = parse_ok(&task_yaml("ready", "2026-12-21", ""));
    assert!(matches!(
        node.approach.unwrap().committed_at,
        Some(Stamp::Date(date)) if date == d(2026, 12, 21)
    ));

    let node = parse_ok(&task_yaml("ready", "2026-12-21T14:05:00-06:00", ""));
    let expected = DateTime::parse_from_rfc3339("2026-12-21T14:05:00-06:00").unwrap();
    match node.approach.unwrap().committed_at {
        Some(Stamp::At(at)) => {
            assert_eq!(at, expected);
            assert_eq!(at.offset().local_minus_utc(), -6 * 3600);
        }
        _ => panic!("expected a timestamp"),
    }
}

#[test]
fn l1_2_blocked_reason_may_be_a_one_line_string() {
    let yaml = task_yaml(
        "blocked",
        "2026-12-21",
        "blocked_on: [operator]\nblocked_reason: Should the watch pair over Bluetooth or the phone?\n",
    );
    let node = parse_ok(&yaml);
    assert!(matches!(node.status, Status::Blocked));
    assert_eq!(node.blocked_on, vec!["operator"]);
    match node.blocked_reason {
        Some(BlockedReason::Line(line)) => {
            assert_eq!(line, "Should the watch pair over Bluetooth or the phone?")
        }
        _ => panic!("expected a one-line blocked_reason"),
    }
}

#[test]
fn l1_2_blocked_reason_may_be_a_question_mapping() {
    let yaml = task_yaml(
        "blocked",
        "2026-12-21",
        &format!("blocked_on: [\"question:q-1\"]\n{QUESTION_REASON}"),
    );
    let node = parse_ok(&yaml);
    match node.blocked_reason {
        Some(BlockedReason::Question(q)) => {
            assert_eq!(q.question_id, "q-1");
            assert_eq!(q.what, "Which transport carries the pairing code?");
            assert_eq!(
                q.context,
                "The device channel exists; a side channel would be new surface."
            );
            assert_eq!(q.options.len(), 2);
            assert_eq!(q.options[0].label, "Device channel");
            assert_eq!(q.options[0].summary, "Reuse what is there.");
            assert_eq!(q.options[1].label, "Side channel");
            assert_eq!(q.escalated_from.as_deref(), Some("demo.other"));
            assert!(matches!(q.escalated_at, Some(Stamp::Date(date)) if date == d(2026, 12, 21)));
        }
        _ => panic!("expected a question mapping"),
    }
}

#[test]
fn l1_2_blocked_on_a_job_or_another_node_needs_no_reason() {
    let yaml = task_yaml(
        "blocked",
        "2026-12-21",
        "blocked_on: [\"job:abc123\", demo.other]\n",
    );
    let node = parse_ok(&yaml);
    assert_eq!(node.blocked_on, vec!["job:abc123", "demo.other"]);
    assert!(node.blocked_reason.is_none());
}

// ── L1-3: cross-field rules ──────────────────────────────────────────────────

#[test]
fn l1_3_blocked_on_operator_without_a_reason_is_a_missing_blocked_reason() {
    let problems = parse_err(&front_matter(&fixture_bytes("operator-no-reason.md")));
    assert!(
        has_problem(&problems, "blocked_reason", ProblemCode::MissingField),
        "{}",
        describe(&problems)
    );
}

#[test]
fn l1_3_blocked_on_a_question_without_a_reason_is_a_missing_blocked_reason() {
    let yaml = task_yaml("blocked", "2026-12-21", "blocked_on: [\"question:q-1\"]\n");
    assert_problem(&yaml, "blocked_reason", ProblemCode::MissingField);
}

#[test]
fn l1_3_a_question_with_fewer_than_two_options_is_invalid() {
    let one_option = "blocked_reason:\n\
          \x20 question_id: q-1\n\
          \x20 what: Which transport?\n\
          \x20 context: Only one idea so far.\n\
          \x20 options:\n\
          \x20   - label: Device channel\n\
          \x20     summary: Reuse what is there.\n";
    let yaml = task_yaml(
        "blocked",
        "2026-12-21",
        &format!("blocked_on: [\"question:q-1\"]\n{one_option}"),
    );
    let problems = parse_err(&yaml);
    assert!(
        has_problem_under(&problems, "blocked_reason", ProblemCode::InvalidValue),
        "{}",
        describe(&problems)
    );
}

#[test]
fn l1_3_priority_on_a_child_is_invalid() {
    assert_problem(
        &task_yaml("ready", "2026-12-21", "priority: high\n"),
        "priority",
        ProblemCode::InvalidValue,
    );
}

#[test]
fn l1_3_tags_on_a_child_are_invalid() {
    let problems = parse_err(&task_yaml("ready", "2026-12-21", "tags: [ios]\n"));
    assert!(
        has_problem_under(&problems, "tags", ProblemCode::InvalidValue),
        "{}",
        describe(&problems)
    );
}

#[test]
fn l1_3_a_priority_outside_the_known_set_is_invalid() {
    assert_problem(
        &root_yaml("priority: urgent\n"),
        "priority",
        ProblemCode::InvalidValue,
    );
}

#[test]
fn l1_3_tags_must_be_kebab_case() {
    let ok_node = parse_ok(&root_yaml("tags: [ios-app, devices]\n"));
    assert_eq!(ok_node.tags, vec!["ios-app", "devices"]);

    for bad in ["iOS", "ios_app", "ios app"] {
        let problems = parse_err(&root_yaml(&format!("tags: [\"{bad}\"]\n")));
        assert!(
            has_problem_under(&problems, "tags", ProblemCode::InvalidValue),
            "tag {bad:?}: {}",
            describe(&problems)
        );
    }
}

#[test]
fn l1_3_a_task_without_an_approach_is_missing_it() {
    let yaml = "node_id: demo.step\ntitle: Step\ngrain: task\nstatus: ready\nparent_id: demo\n\
                done_when: It works.\ncreated: 2026-12-21\nupdated: 2026-12-21\n";
    assert_problem(yaml, "approach", ProblemCode::MissingField);
}

#[test]
fn l1_3_a_task_without_done_when_is_missing_it() {
    let yaml = "node_id: demo.step\ntitle: Step\ngrain: task\nstatus: ready\nparent_id: demo\n\
                approach:\n  summary: Do the thing.\ncreated: 2026-12-21\nupdated: 2026-12-21\n";
    assert_problem(yaml, "done_when", ProblemCode::MissingField);
}

#[test]
fn l1_3_a_goal_needs_neither_approach_nor_done_when() {
    let node = parse_ok(&root_yaml(""));
    assert!(node.approach.is_none());
    assert!(node.done_when.is_none());
}

#[test]
fn l1_3_an_approach_without_a_summary_names_the_nested_field() {
    let yaml = "node_id: demo.step\ntitle: Step\ngrain: task\nstatus: ready\nparent_id: demo\n\
                approach:\n  touches: [src/a.rs]\ndone_when: It works.\n\
                created: 2026-12-21\nupdated: 2026-12-21\n";
    assert_problem(yaml, "approach.summary", ProblemCode::MissingField);
}

#[test]
fn l1_3_a_bad_committed_at_names_the_nested_field() {
    assert_problem(
        &task_yaml("ready", "yesterday", ""),
        "approach.committed_at",
        ProblemCode::InvalidValue,
    );
}

#[test]
fn l1_3_a_bad_resolution_kind_names_the_list_element() {
    let extra = "conflicts_with: [demo.a, demo.b]\n\
        resolution:\n\
        \x20 - with: demo.a\n\
        \x20   kind: reorder\n\
        \x20   conflict: file\n\
        \x20   detail: a runs first\n\
        \x20   at: 2026-12-21\n\
        \x20 - with: demo.b\n\
        \x20   kind: bogus\n\
        \x20   conflict: file\n\
        \x20   detail: nothing sensible\n\
        \x20   at: 2026-12-21\n";
    assert_problem(
        &task_yaml("ready", "2026-12-21", extra),
        "resolution[1].kind",
        ProblemCode::InvalidValue,
    );
}

#[test]
fn l1_3_the_parent_id_key_is_required_even_for_a_root() {
    let yaml = "node_id: demo\ntitle: Demo\ngrain: goal\nstatus: framing\n\
                created: 2026-12-21\nupdated: 2026-12-21\n";
    assert_problem(yaml, "parent_id", ProblemCode::MissingField);
}

#[test]
fn l1_3_an_unknown_grain_and_a_malformed_date_are_invalid_values() {
    assert_problem(
        &root_yaml("").replace("grain: goal", "grain: epic"),
        "grain",
        ProblemCode::InvalidValue,
    );
    assert_problem(
        &root_yaml("").replace("created: 2026-12-21", "created: 2026-13-45"),
        "created",
        ProblemCode::InvalidValue,
    );
}

#[test]
fn l1_3_yaml_that_cannot_be_read_at_all_is_unparseable() {
    let problems = parse_err("title: [never closed\nstatus: ready\n");
    assert!(
        problems.iter().any(|p| p.code == ProblemCode::Unparseable),
        "{}",
        describe(&problems)
    );
}

// ── L1-4: locating the front matter ──────────────────────────────────────────

#[test]
fn l1_4_a_file_that_does_not_open_with_a_fence_has_no_front_matter() {
    assert!(matches!(
        split(&fixture_bytes("no-front-matter.md")),
        Split::NoFrontMatter
    ));
    assert!(matches!(split(b""), Split::NoFrontMatter));
}

#[test]
fn l1_4_a_fence_that_is_never_closed_is_reported_as_unclosed() {
    assert!(matches!(
        split(&fixture_bytes("unclosed.md")),
        Split::Unclosed
    ));
}

#[test]
fn l1_4_split_reports_exact_offsets_with_lf_endings() {
    let bytes = b"---\ntitle: x\n---\nbody\n";
    assert_eq!(block(bytes), (4, 13, 17));
    let (start, end, body) = block(bytes);
    assert_eq!(&bytes[start..end], b"title: x\n");
    assert_eq!(&bytes[body..], b"body\n");
}

#[test]
fn l1_4_split_reports_exact_offsets_with_crlf_endings() {
    let bytes = b"---\r\ntitle: x\r\n---\r\nbody\r\n";
    assert_eq!(block(bytes), (5, 15, 20));
    let (start, end, body) = block(bytes);
    assert_eq!(&bytes[start..end], b"title: x\r\n");
    assert_eq!(&bytes[body..], b"body\r\n");
}

#[test]
fn l1_4_a_closing_fence_at_the_very_end_of_the_file_leaves_an_empty_body() {
    let bytes = b"---\na: 1\n---";
    assert_eq!(block(bytes), (4, 9, 12));
}

#[test]
fn l1_4_an_empty_front_matter_block_is_still_a_block() {
    assert_eq!(block(b"---\n---\nbody\n"), (4, 4, 8));
}

#[test]
fn l1_4_a_horizontal_rule_in_the_body_is_not_the_closing_fence() {
    let bytes = b"---\na: 1\n---\ntext\n---\nmore\n";
    let (start, end, body) = block(bytes);
    assert_eq!(&bytes[start..end], b"a: 1\n");
    assert_eq!(&bytes[body..], b"text\n---\nmore\n");
}

#[test]
fn l1_4_split_finds_the_block_in_real_fixtures_in_both_line_endings() {
    for name in FIXTURES_WITH_FRONT_MATTER {
        let lf = fixture_bytes(name);
        let (start, end, body) = block(&lf);
        assert_eq!(&lf[start - 4..start], b"---\n", "{name}: opening fence");
        assert_eq!(&lf[end..end + 4], b"---\n", "{name}: closing fence");
        assert_eq!(body, end + 4, "{name}: body starts after the closing fence");

        let crlf_bytes = crlf(&lf);
        let (start, end, body) = block(&crlf_bytes);
        assert_eq!(
            &crlf_bytes[start - 5..start],
            b"---\r\n",
            "{name}: CRLF opening"
        );
        assert_eq!(
            &crlf_bytes[end..end + 5],
            b"---\r\n",
            "{name}: CRLF closing"
        );
        assert_eq!(body, end + 5, "{name}: CRLF body offset");
    }
}

// ── L1-5: unedited front matter renders byte-identical ──────────────────────

#[test]
fn l1_5_an_unedited_front_matter_renders_byte_identical() {
    for name in FIXTURES_WITH_FRONT_MATTER {
        let yaml = front_matter(&fixture_bytes(name));
        assert_eq!(FrontMatterText::new(&yaml).render(), yaml, "{name}");
    }
}

#[test]
fn l1_5_an_unedited_crlf_front_matter_renders_byte_identical() {
    for name in FIXTURES_WITH_FRONT_MATTER {
        let bytes = crlf(&fixture_bytes(name));
        assert!(bytes.windows(2).any(|w| w == b"\r\n"));
        let yaml = front_matter(&bytes);
        assert_eq!(FrontMatterText::new(&yaml).render(), yaml, "{name} (CRLF)");
    }
}

#[test]
fn l1_5_get_raw_returns_the_whole_entry_with_its_line_ending() {
    let root = FrontMatterText::new(&front_matter(&fixture_bytes("root.md")));
    assert_eq!(root.get_raw("status").as_deref(), Some("status: framing\n"));
    assert!(root.get_raw("approach").is_none());

    let child = FrontMatterText::new(&front_matter(&fixture_bytes("child-task.md")));
    let approach = child.get_raw("approach").expect("approach entry");
    assert!(approach.starts_with("approach:\n  summary: Phone relays"));
    assert!(approach.ends_with("  committed_at: 2026-12-21\n"));
    assert!(!approach.contains("done_when"));

    let crlf_text = crlf(&fixture_bytes("comments-unknown.md"));
    let commented = FrontMatterText::new(&front_matter(&crlf_text));
    assert_eq!(
        commented.get_raw("title").as_deref(),
        Some("title: Sync watch settings\r\n")
    );
}

#[test]
fn l1_5_get_raw_of_a_commented_line_stays_on_that_line() {
    let fm = FrontMatterText::new(&front_matter(&fixture_bytes("comments-unknown.md")));
    let raw = fm.get_raw("status").expect("status entry");
    assert!(raw.starts_with("status: ready"));
    assert!(raw.ends_with('\n'));
    assert_eq!(raw.lines().count(), 1);
}

// ── L1-6: edits touch only the edited key ───────────────────────────────────

fn top_level_key(line: &str) -> Option<&str> {
    let indented = line.starts_with(char::is_whitespace);
    if indented || line.starts_with('#') || line.starts_with('-') {
        return None;
    }
    line.find(':').map(|i| &line[..i])
}

fn top_level_keys(fm: &str) -> Vec<String> {
    fm.lines()
        .filter_map(top_level_key)
        .map(str::to_string)
        .collect()
}

/// Every line of `fm` except the entries belonging to `keys`.
fn lines_outside(fm: &str, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in fm.lines() {
        if let Some(key) = top_level_key(line) {
            skipping = keys.contains(&key);
        } else if skipping && (line.starts_with(char::is_whitespace) || line.starts_with('-')) {
            // continuation of the entry being skipped
        } else {
            skipping = false;
        }
        if !skipping {
            out.push(line.to_string());
        }
    }
    out
}

/// After an edit of exactly `keys`: the opening fence and the closing fence
/// plus body are byte-identical, every other front matter line is unchanged,
/// and key order is preserved (new keys appended in the order given).
fn assert_only_changed(before: &[u8], after: &[u8], keys: &[&str]) {
    let (b_start, b_end, _) = block(before);
    let (a_start, a_end, _) = block(after);
    assert_eq!(
        &before[..b_start],
        &after[..a_start],
        "opening fence changed"
    );
    assert_eq!(
        &before[b_end..],
        &after[a_end..],
        "closing fence or body bytes changed"
    );

    let before_fm = front_matter(before);
    let after_fm = front_matter(after);
    assert_eq!(
        lines_outside(&before_fm, keys),
        lines_outside(&after_fm, keys),
        "a line outside {keys:?} changed"
    );

    let mut expected_order = top_level_keys(&before_fm);
    for key in keys {
        if !expected_order.iter().any(|k| k == key) {
            expected_order.push((*key).to_string());
        }
    }
    assert_eq!(
        top_level_keys(&after_fm),
        expected_order,
        "key order changed"
    );
}

fn rewrite(path: &Path, edit: impl FnOnce(&mut FrontMatterText)) -> WriteOutcome {
    let bytes = fs::read(path).unwrap();
    ok(
        rewrite_front_matter(path, &sha256_hex(&bytes), edit),
        "rewrite_front_matter",
    )
}

fn approach_value() -> YamlOut {
    map(vec![
        (
            "summary",
            s("Settings sync rides the paired channel and batches writes."),
        ),
        ("commits_to", list(&["Settings are last-write-wins."])),
        (
            "touches",
            list(&["src/devices/settings.rs", "src/devices/settings_tests.rs"]),
        ),
        (
            "interfaces",
            map(vec![
                ("changes", list(&["SettingsBatch"])),
                ("uses", list(&["DeviceChannel"])),
            ]),
        ),
        ("constraints_read", list(&["apple-watch.pairing"])),
        ("committed_at", YamlOut::Date(d(2026, 12, 22))),
    ])
}

fn resolution_value() -> YamlOut {
    YamlOut::List(vec![
        map(vec![
            ("with", s("apple-watch.pairing")),
            ("kind", s("reorder")),
            ("conflict", s("file")),
            (
                "detail",
                s("settings sync runs after pairing; both edit pairing.rs"),
            ),
            ("at", YamlOut::Date(d(2026, 12, 22))),
            ("first", s("apple-watch.pairing")),
        ]),
        map(vec![
            ("with", s("apple-watch.watch-complications")),
            ("kind", s("accept")),
            ("conflict", s("semantic")),
            ("detail", s("the wording overlaps but does not collide")),
            ("at", YamlOut::Date(d(2026, 12, 22))),
            ("reason", s("the operator accepted the overlap")),
        ]),
    ])
}

#[test]
fn l1_6_setting_status_changes_that_key_and_nothing_else() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();

    let outcome = rewrite(&path, |fm| fm.set("status", &s("in-progress")));
    assert!(matches!(outcome, WriteOutcome::Written { .. }));

    let after = fs::read(&path).unwrap();
    assert_only_changed(&before, &after, &["status"]);
    let node = parse_ok(&front_matter(&after));
    assert!(matches!(node.status, Status::InProgress));
    // The unknown key and every comment line are still there, verbatim.
    let text = String::from_utf8(after).unwrap();
    assert!(text.contains("reviewer_notes: keep an eye on the keychain access group\n"));
    assert!(text.contains("# Lambert node file. Edited by hand and by tools.\n"));
    assert!(text.contains("# approach is filled in by the framer\n"));
    assert!(text.contains("# end of front matter comment\n"));
}

#[test]
fn l1_6_replacing_an_approach_with_a_nested_map_changes_only_that_block() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();

    rewrite(&path, |fm| fm.set("approach", &approach_value()));

    let after = fs::read(&path).unwrap();
    assert_only_changed(&before, &after, &["approach"]);

    let node = parse_ok(&front_matter(&after));
    let approach = node.approach.expect("approach");
    assert_eq!(
        approach.summary,
        "Settings sync rides the paired channel and batches writes."
    );
    assert_eq!(approach.commits_to, vec!["Settings are last-write-wins."]);
    assert_eq!(
        approach.touches,
        vec!["src/devices/settings.rs", "src/devices/settings_tests.rs"]
    );
    assert_eq!(approach.constraints_read, vec!["apple-watch.pairing"]);
    let interfaces = approach.interfaces.expect("interfaces");
    assert_eq!(interfaces.changes, vec!["SettingsBatch"]);
    assert_eq!(interfaces.uses, vec!["DeviceChannel"]);
    assert!(matches!(
        approach.committed_at,
        Some(Stamp::Date(date)) if date == d(2026, 12, 22)
    ));
}

#[test]
fn l1_6_adding_a_resolution_list_of_maps_appends_it_without_disturbing_the_rest() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();

    rewrite(&path, |fm| {
        fm.set(
            "conflicts_with",
            &list(&["apple-watch.pairing", "apple-watch.watch-complications"]),
        );
        fm.set("resolution", &resolution_value());
    });

    let after = fs::read(&path).unwrap();
    assert_only_changed(&before, &after, &["conflicts_with", "resolution"]);

    let node = parse_ok(&front_matter(&after));
    assert_eq!(node.resolution.len(), 2);
    assert_eq!(node.resolution[0].with, "apple-watch.pairing");
    assert!(matches!(node.resolution[0].kind, ResolutionKind::Reorder));
    assert!(matches!(node.resolution[0].conflict, ConflictKind::File));
    assert_eq!(
        node.resolution[0].detail,
        "settings sync runs after pairing; both edit pairing.rs"
    );
    assert!(matches!(node.resolution[0].at, Stamp::Date(date) if date == d(2026, 12, 22)));
    assert_eq!(
        node.resolution[0].first.as_deref(),
        Some("apple-watch.pairing")
    );
    assert!(matches!(node.resolution[1].kind, ResolutionKind::Accept));
    assert_eq!(
        node.resolution[1].reason.as_deref(),
        Some("the operator accepted the overlap")
    );
}

#[test]
fn l1_6_successive_edits_compose_and_each_leaves_the_rest_alone() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let original = fs::read(&path).unwrap();

    rewrite(&path, |fm| fm.set("status", &s("in-progress")));
    rewrite(&path, |fm| fm.set("approach", &approach_value()));
    rewrite(&path, |fm| {
        fm.set("conflicts_with", &list(&["apple-watch.pairing"]));
        fm.set("resolution", &resolution_value());
    });

    let after = fs::read(&path).unwrap();
    assert_only_changed(
        &original,
        &after,
        &["status", "approach", "conflicts_with", "resolution"],
    );
    let node = parse_ok(&front_matter(&after));
    assert!(matches!(node.status, Status::InProgress));
    assert_eq!(node.resolution.len(), 2);
    assert_eq!(node.approach.unwrap().touches.len(), 2);
}

#[test]
fn l1_6_the_body_is_byte_identical_including_a_horizontal_rule_and_trailing_prose() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();
    let (_, _, body_start) = block(&before);

    rewrite(&path, |fm| fm.set("status", &s("done")));

    let after = fs::read(&path).unwrap();
    let (_, _, new_body_start) = block(&after);
    assert_eq!(&before[body_start..], &after[new_body_start..]);
}

#[test]
fn l1_6_editing_a_crlf_file_keeps_crlf_throughout() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("crlf.md");
    let before = crlf(&fixture_bytes("comments-unknown.md"));
    fs::write(&path, &before).unwrap();

    rewrite(&path, |fm| {
        fm.set("status", &s("in-progress"));
        fm.set("approach", &approach_value());
        fm.set(
            "conflicts_with",
            &list(&["apple-watch.pairing", "apple-watch.watch-complications"]),
        );
        fm.set("resolution", &resolution_value());
    });

    let after = fs::read(&path).unwrap();
    assert!(!has_bare_lf(&after), "a bare LF crept into a CRLF file");
    assert_only_changed(
        &before,
        &after,
        &["status", "approach", "conflicts_with", "resolution"],
    );
    let node = parse_ok(&front_matter(&after));
    assert!(matches!(node.status, Status::InProgress));
    assert_eq!(node.resolution.len(), 2);
}

#[test]
fn l1_6_removing_a_key_removes_its_whole_entry_and_nothing_else() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();

    rewrite(&path, |fm| fm.remove("reviewer_notes"));
    let after = fs::read(&path).unwrap();
    let after_fm = front_matter(&after);
    assert!(!after_fm.contains("reviewer_notes"));
    assert_eq!(
        lines_outside(&front_matter(&before), &["reviewer_notes"]),
        after_fm.lines().map(str::to_string).collect::<Vec<_>>()
    );

    rewrite(&path, |fm| fm.remove("approach"));
    let after_fm = front_matter(&fs::read(&path).unwrap());
    assert!(!after_fm.contains("summary:"));
    assert!(!after_fm.contains("src/devices/settings.rs"));
    assert!(after_fm.contains("done_when: Changing a setting"));
}

#[test]
fn l1_6_removing_a_key_that_is_not_there_changes_nothing() {
    let yaml = front_matter(&fixture_bytes("comments-unknown.md"));
    let mut fm = FrontMatterText::new(&yaml);
    fm.remove("no_such_key");
    assert_eq!(fm.render(), yaml);
}

// ── L1-7: comments, ordering, quoting, line endings ─────────────────────────

#[test]
fn l1_7_a_trailing_comment_survives_setting_a_single_line_key() {
    let mut fm = FrontMatterText::new(
        "title: Old\nstatus: ready   # advanced by Mother\nupdated: 2026-12-21 # bumped\n",
    );
    fm.set("status", &s("in-progress"));
    fm.set("updated", &YamlOut::Date(d(2026, 12, 22)));

    let rendered = fm.render();
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "title: Old");
    assert!(lines[1].starts_with("status: in-progress"), "{}", lines[1]);
    assert!(lines[1].ends_with("# advanced by Mother"), "{}", lines[1]);
    assert!(lines[2].starts_with("updated: 2026-12-22"), "{}", lines[2]);
    assert!(lines[2].ends_with("# bumped"), "{}", lines[2]);
}

#[test]
fn l1_7_trailing_comments_in_a_real_file_survive_edits_to_their_own_lines() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    rewrite(&path, |fm| {
        fm.set("status", &s("in-progress"));
        fm.set("updated", &YamlOut::Date(d(2026, 12, 22)));
        fm.set("node_id", &s("apple-watch.watch-settings-sync"));
    });

    let text = String::from_utf8(fs::read(&path).unwrap()).unwrap();
    let line = |prefix: &str| {
        text.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix} line"))
            .to_string()
    };
    assert!(line("status:").ends_with("# advanced by Mother"));
    assert!(line("updated:").starts_with("updated: 2026-12-22"));
    assert!(line("updated:").ends_with("# bumped by the tools"));
    assert!(line("node_id:").ends_with("# never renamed"));
}

#[test]
fn l1_7_a_new_key_is_appended_after_the_existing_ones() {
    let mut fm = FrontMatterText::new("title: Old\nstatus: ready\n");
    fm.set("priority", &s("high"));
    assert_eq!(fm.render(), "title: Old\nstatus: ready\npriority: high\n");
}

#[test]
fn l1_7_setting_an_existing_key_keeps_its_position() {
    let mut fm = FrontMatterText::new("title: Old\nstatus: ready\nupdated: 2026-12-21\n");
    fm.set("title", &s("New"));
    assert_eq!(
        fm.render(),
        "title: New\nstatus: ready\nupdated: 2026-12-21\n"
    );
}

#[test]
fn l1_7_plain_strings_stay_plain() {
    for text in [
        "in-progress",
        "Pair the watch through the phone",
        "src/devices/pairing.rs",
    ] {
        let mut fm = FrontMatterText::new("title: old\n");
        fm.set("title", &s(text));
        assert_eq!(fm.render(), format!("title: {text}\n"));
    }
}

#[test]
fn l1_7_strings_that_yaml_would_misread_are_quoted_and_read_back_unchanged() {
    for text in [
        "true",
        "12",
        "null",
        "a: b",
        "see #12",
        "x #y",
        "A watch shows \"Paired\" within 10 s.",
    ] {
        let mut fm = FrontMatterText::new("title: old\n");
        fm.set("title", &s(text));
        let rendered = fm.render();

        let value: serde_yaml::Value = serde_yaml::from_str(&rendered)
            .unwrap_or_else(|e| panic!("{text:?} rendered as invalid YAML ({e}):\n{rendered}"));
        assert_eq!(
            value["title"].as_str(),
            Some(text),
            "{text:?} did not read back as the same string:\n{rendered}"
        );
        if matches!(text, "true" | "12" | "null" | "a: b" | "see #12" | "x #y") {
            assert_ne!(
                rendered,
                format!("title: {text}\n"),
                "{text:?} must not be written plain"
            );
        }
    }
}

#[test]
fn l1_7_dates_and_booleans_render_as_yaml_scalars() {
    let mut fm = FrontMatterText::new("updated: 2026-12-21\n");
    fm.set("updated", &YamlOut::Date(d(2026, 12, 22)));
    fm.set("flag", &YamlOut::Bool(true));
    assert_eq!(fm.render(), "updated: 2026-12-22\nflag: true\n");
}

#[test]
fn l1_7_null_reads_back_as_absent() {
    let abandoned =
        root_yaml("superseded_by: demo.next\n").replace("status: framing", "status: abandoned");
    let mut fm = FrontMatterText::new(&abandoned);
    fm.set("superseded_by", &YamlOut::Null);
    let node = parse_ok(&fm.render());
    assert!(node.superseded_by.is_none());
}

#[test]
fn l1_7_new_lines_follow_the_files_own_line_ending() {
    let mut fm = FrontMatterText::new("title: a\r\nstatus: ready\r\n");
    fm.set("status", &s("done"));
    assert_eq!(fm.render(), "title: a\r\nstatus: done\r\n");

    fm.set("updated", &YamlOut::Date(d(2026, 12, 22)));
    fm.set("approach", &approach_value());
    let rendered = fm.render();
    assert!(rendered.contains("updated: 2026-12-22\r\n"));
    assert!(
        !has_bare_lf(rendered.as_bytes()),
        "new lines in a CRLF file must end in CRLF:\n{rendered:?}"
    );
}

#[test]
fn l1_7_new_lines_in_an_lf_file_never_gain_a_carriage_return() {
    let mut fm = FrontMatterText::new("title: a\nstatus: ready\n");
    fm.set("approach", &approach_value());
    fm.set("resolution", &resolution_value());
    assert!(!fm.render().contains('\r'));
}

// ── L1-8: stale reads and no-op edits ───────────────────────────────────────

#[test]
fn l1_8_a_file_changed_between_read_and_write_is_a_conflict_and_the_other_change_is_kept() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let read_sha = sha256_hex(&fs::read(&path).unwrap());

    // Someone else edits the file after we read it.
    let mut theirs = fs::read(&path).unwrap();
    theirs.extend_from_slice(b"\nA late addition from another editor.\n");
    fs::write(&path, &theirs).unwrap();

    let result = rewrite_front_matter(&path, &read_sha, |fm| fm.set("status", &s("done")));
    match err(result, "stale rewrite") {
        WriteError::Conflict { path: p } => assert_eq!(p, path),
        other => panic!("expected Conflict, got {}", kind(&other)),
    }
    assert_eq!(
        fs::read(&path).unwrap(),
        theirs,
        "the other change must survive"
    );
}

#[test]
fn l1_8_a_conflict_leaves_no_temporary_files_behind() {
    let (dir, path) = temp_copy("root.md");
    let stale = sha256_hex(b"not what is on disk");
    let _ = err(
        rewrite_front_matter(&path, &stale, |fm| fm.set("status", &s("ready"))),
        "stale rewrite",
    );
    assert_eq!(dir_names(dir.path()), vec!["root.md"]);
}

#[test]
fn l1_8_a_successful_write_reports_before_and_after_hashes_and_leaves_one_file() {
    let (dir, path) = temp_copy("root.md");
    let before = fs::read(&path).unwrap();

    let outcome = rewrite(&path, |fm| fm.set("status", &s("ready")));
    let after = fs::read(&path).unwrap();
    assert_ne!(before, after);
    match outcome {
        WriteOutcome::Written {
            before_sha256,
            after_sha256,
        } => {
            assert_eq!(before_sha256, sha256_hex(&before));
            assert_eq!(after_sha256, sha256_hex(&after));
        }
        WriteOutcome::Unchanged => panic!("expected the edit to be written"),
    }
    assert_eq!(dir_names(dir.path()), vec!["root.md"]);
}

#[test]
fn l1_8_an_edit_that_changes_nothing_is_unchanged_and_the_file_is_not_touched() {
    let (_dir, path) = temp_copy("comments-unknown.md");
    let before = fs::read(&path).unwrap();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    let outcome = rewrite(&path, |_fm| {});
    assert!(matches!(outcome, WriteOutcome::Unchanged));

    // Setting a key to the value it already has is also a no-op.
    let outcome = rewrite(&path, |fm| fm.set("status", &s("ready")));
    assert!(matches!(outcome, WriteOutcome::Unchanged));

    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
}

#[test]
fn l1_8_rewriting_a_file_with_no_front_matter_is_refused_and_leaves_it_alone() {
    let (_dir, path) = temp_copy("no-front-matter.md");
    let before = fs::read(&path).unwrap();
    let result = rewrite_front_matter(&path, &sha256_hex(&before), |fm| {
        fm.set("status", &s("ready"))
    });
    match err(result, "no front matter") {
        WriteError::NoFrontMatter { path: p } => assert_eq!(p, path),
        other => panic!("expected NoFrontMatter, got {}", kind(&other)),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn l1_8_rewriting_a_file_with_unclosed_front_matter_is_refused_and_leaves_it_alone() {
    let (_dir, path) = temp_copy("unclosed.md");
    let before = fs::read(&path).unwrap();
    let result = rewrite_front_matter(&path, &sha256_hex(&before), |fm| {
        fm.set("status", &s("ready"))
    });
    match err(result, "unclosed") {
        WriteError::Unclosed { path: p } => assert_eq!(p, path),
        other => panic!("expected Unclosed, got {}", kind(&other)),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn l1_8_sha256_hex_is_the_lowercase_hex_digest() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

// ── L1-9: change sets are all-or-nothing ────────────────────────────────────

fn set_status_op(path: &Path, read_sha: &str, value: &str) -> FileOp {
    FileOp::Edit {
        path: path.to_path_buf(),
        read_sha256: read_sha.to_string(),
        edits: vec![KeyEdit::Set("status".to_string(), s(value))],
    }
}

fn sha_of(path: &Path) -> String {
    sha256_hex(&fs::read(path).unwrap())
}

#[test]
fn l1_9_one_stale_edit_among_three_writes_nothing() {
    let dir = TempDir::new().unwrap();
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let f2 = copy_into(dir.path(), "child-task.md", "two.md");
    let f3 = copy_into(dir.path(), "comments-unknown.md", "three.md");
    let new_file = dir.path().join("new-node.md");
    let (o1, o3) = (fs::read(&f1).unwrap(), fs::read(&f3).unwrap());
    let (sha1, sha2, sha3) = (sha_of(&f1), sha_of(&f2), sha_of(&f3));

    // Someone changes the middle file after the change set was planned.
    let mut theirs = fs::read(&f2).unwrap();
    theirs.extend_from_slice(b"\nsomeone else was here\n");
    fs::write(&f2, &theirs).unwrap();

    let cs = Changeset {
        ops: vec![
            set_status_op(&f1, &sha1, "ready"),
            set_status_op(&f2, &sha2, "done"),
            set_status_op(&f3, &sha3, "in-progress"),
            FileOp::Create {
                path: new_file.clone(),
                bytes: b"---\nnode_id: x\n---\n".to_vec(),
            },
        ],
    };
    match err(apply_changeset(&cs), "stale change set") {
        WriteError::Conflict { path } => assert_eq!(path, f2),
        other => panic!("expected Conflict, got {}", kind(&other)),
    }

    assert_eq!(fs::read(&f1).unwrap(), o1);
    assert_eq!(
        fs::read(&f2).unwrap(),
        theirs,
        "the other change must survive"
    );
    assert_eq!(fs::read(&f3).unwrap(), o3);
    assert!(!new_file.exists(), "the Create must not have happened");
    assert_eq!(
        dir_names(dir.path()),
        vec!["one.md", "three.md", "two.md"],
        "no temporary files left behind"
    );
}

#[test]
fn l1_9_a_create_over_an_existing_path_writes_nothing() {
    let dir = TempDir::new().unwrap();
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let existing = copy_into(dir.path(), "child-task.md", "two.md");
    let (o1, oexisting) = (fs::read(&f1).unwrap(), fs::read(&existing).unwrap());
    let sha1 = sha_of(&f1);

    let cs = Changeset {
        ops: vec![
            set_status_op(&f1, &sha1, "ready"),
            FileOp::Create {
                path: existing.clone(),
                bytes: b"---\nnode_id: clobber\n---\n".to_vec(),
            },
        ],
    };
    match err(apply_changeset(&cs), "create over existing") {
        WriteError::Exists { path } => assert_eq!(path, existing),
        other => panic!("expected Exists, got {}", kind(&other)),
    }
    assert_eq!(fs::read(&f1).unwrap(), o1);
    assert_eq!(fs::read(&existing).unwrap(), oexisting);
    assert_eq!(dir_names(dir.path()), vec!["one.md", "two.md"]);
}

#[test]
fn l1_9_a_valid_change_set_writes_every_file_and_reports_hashes() {
    let dir = TempDir::new().unwrap();
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let f2 = copy_into(dir.path(), "comments-unknown.md", "two.md");
    let legacy = copy_into(dir.path(), "no-front-matter.md", "legacy.md");
    let created = dir.path().join("created.md");
    let (sha1, sha2, sha_legacy) = (sha_of(&f1), sha_of(&f2), sha_of(&legacy));
    let legacy_original = fs::read(&legacy).unwrap();
    let new_bytes = b"---\nnode_id: demo\ntitle: Demo\n---\nBody\n".to_vec();
    let block_text = "node_id: legacy\ntitle: Legacy\ngrain: goal\nstatus: done\nparent_id: null\n\
                      created: 2026-12-21\nupdated: 2026-12-21\n";

    let cs = Changeset {
        ops: vec![
            set_status_op(&f1, &sha1, "ready"),
            FileOp::Edit {
                path: f2.clone(),
                read_sha256: sha2.clone(),
                edits: vec![
                    KeyEdit::Set("status".to_string(), s("in-progress")),
                    KeyEdit::Remove("reviewer_notes".to_string()),
                ],
            },
            FileOp::Prepend {
                path: legacy.clone(),
                read_sha256: sha_legacy.clone(),
                block: block_text.to_string(),
            },
            FileOp::Create {
                path: created.clone(),
                bytes: new_bytes.clone(),
            },
        ],
    };
    let applied = ok(apply_changeset(&cs), "valid change set");
    assert_eq!(applied.len(), 4);

    let find = |p: &Path| {
        applied
            .iter()
            .find(|a| a.path == p)
            .unwrap_or_else(|| panic!("no Applied entry for {}", p.display()))
    };
    for (path, before) in [(&f1, &sha1), (&f2, &sha2), (&legacy, &sha_legacy)] {
        let a = find(path.as_path());
        assert_eq!(a.before_sha256.as_deref(), Some(before.as_str()));
        assert_eq!(a.after_sha256, sha_of(path));
        assert_ne!(&a.after_sha256, before);
    }
    let a = find(created.as_path());
    assert!(a.before_sha256.is_none(), "a Create has no before hash");
    assert_eq!(a.after_sha256, sha256_hex(&new_bytes));

    assert_eq!(fs::read(&created).unwrap(), new_bytes);
    assert!(matches!(
        parse_ok(&front_matter(&fs::read(&f1).unwrap())).status,
        Status::Ready
    ));
    let two = String::from_utf8(fs::read(&f2).unwrap()).unwrap();
    assert!(two.contains("status: in-progress"));
    assert!(!two.contains("reviewer_notes"));
    let mut expected_legacy = format!("---\n{block_text}---\n").into_bytes();
    expected_legacy.extend_from_slice(&legacy_original);
    assert_eq!(fs::read(&legacy).unwrap(), expected_legacy);
    assert_eq!(
        dir_names(dir.path()),
        vec!["created.md", "legacy.md", "one.md", "two.md"]
    );
}

/// Runs `apply_changeset_with_rename`, failing the `fail_at`-th rename
/// (1-based) and really renaming the rest. Returns the error kind and the
/// destinations the seam was asked to rename into, in order.
fn apply_failing_at(cs: &Changeset, fail_at: usize) -> (&'static str, Vec<PathBuf>) {
    let mut calls = 0usize;
    let mut dests: Vec<PathBuf> = Vec::new();
    let mut rename = |tmp: &Path, dest: &Path| -> io::Result<()> {
        calls += 1;
        dests.push(dest.to_path_buf());
        if calls == fail_at {
            Err(io::Error::other("injected rename failure"))
        } else {
            fs::rename(tmp, dest)
        }
    };
    let e = err(
        apply_changeset_with_rename(cs, &mut rename),
        "change set with a failing rename",
    );
    (kind(&e), dests)
}

#[test]
fn l1_9_a_rename_failure_on_the_second_file_restores_the_first() {
    let dir = TempDir::new().unwrap();
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let f2 = copy_into(dir.path(), "comments-unknown.md", "two.md");
    let (o1, o2) = (fs::read(&f1).unwrap(), fs::read(&f2).unwrap());
    let cs = Changeset {
        ops: vec![
            set_status_op(&f1, &sha_of(&f1), "ready"),
            set_status_op(&f2, &sha_of(&f2), "in-progress"),
        ],
    };

    let (error_kind, dests) = apply_failing_at(&cs, 2);

    assert_eq!(error_kind, "Io");
    assert_eq!(
        &dests[..2],
        &[f1.clone(), f2.clone()],
        "renames happen per op, in order"
    );
    assert_eq!(
        fs::read(&f1).unwrap(),
        o1,
        "the first file must be restored"
    );
    assert_eq!(fs::read(&f2).unwrap(), o2);
    assert_eq!(dir_names(dir.path()), vec!["one.md", "two.md"]);
}

#[test]
fn l1_9_a_rename_failure_removes_files_the_change_set_had_already_created() {
    let dir = TempDir::new().unwrap();
    let created = dir.path().join("created.md");
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let f2 = copy_into(dir.path(), "comments-unknown.md", "two.md");
    let (o1, o2) = (fs::read(&f1).unwrap(), fs::read(&f2).unwrap());
    let cs = Changeset {
        ops: vec![
            FileOp::Create {
                path: created.clone(),
                bytes: b"---\nnode_id: demo\n---\n".to_vec(),
            },
            set_status_op(&f1, &sha_of(&f1), "ready"),
            set_status_op(&f2, &sha_of(&f2), "in-progress"),
        ],
    };

    let (error_kind, _) = apply_failing_at(&cs, 2);

    assert_eq!(error_kind, "Io");
    assert!(!created.exists(), "the created file must be removed");
    assert_eq!(fs::read(&f1).unwrap(), o1);
    assert_eq!(fs::read(&f2).unwrap(), o2);
    assert_eq!(dir_names(dir.path()), vec!["one.md", "two.md"]);
}

#[test]
fn l1_9_a_rename_failure_late_in_the_set_rolls_back_everything_before_it() {
    let dir = TempDir::new().unwrap();
    let created = dir.path().join("created.md");
    let f1 = copy_into(dir.path(), "root.md", "one.md");
    let f2 = copy_into(dir.path(), "comments-unknown.md", "two.md");
    let (o1, o2) = (fs::read(&f1).unwrap(), fs::read(&f2).unwrap());
    let cs = Changeset {
        ops: vec![
            FileOp::Create {
                path: created.clone(),
                bytes: b"---\nnode_id: demo\n---\n".to_vec(),
            },
            set_status_op(&f1, &sha_of(&f1), "ready"),
            set_status_op(&f2, &sha_of(&f2), "in-progress"),
        ],
    };

    let (error_kind, _) = apply_failing_at(&cs, 3);

    assert_eq!(error_kind, "Io");
    assert!(!created.exists());
    assert_eq!(fs::read(&f1).unwrap(), o1);
    assert_eq!(fs::read(&f2).unwrap(), o2);
    assert_eq!(dir_names(dir.path()), vec!["one.md", "two.md"]);
}

#[test]
fn l1_9_an_empty_change_set_applies_to_nothing() {
    let applied = ok(apply_changeset(&Changeset::default()), "empty change set");
    assert!(applied.is_empty());
}

// ── L1-10: prepending front matter and creating node files ──────────────────

const LEGACY_BLOCK: &str = "node_id: plans-repository\n\
    title: Plans repository\n\
    grain: goal\n\
    status: abandoned\n\
    parent_id: null\n\
    superseded_by: dev-plans\n\
    created: 2026-12-21\n\
    updated: 2026-12-21\n";

#[test]
fn l1_10_prepend_adds_a_block_and_keeps_the_original_bytes_after_it() {
    let (_dir, path) = temp_copy("no-front-matter.md");
    let original = fs::read(&path).unwrap();

    let outcome = ok(
        prepend_front_matter(&path, &sha256_hex(&original), LEGACY_BLOCK),
        "prepend",
    );

    let mut expected = format!("---\n{LEGACY_BLOCK}---\n").into_bytes();
    expected.extend_from_slice(&original);
    let after = fs::read(&path).unwrap();
    assert_eq!(after, expected);
    match outcome {
        WriteOutcome::Written {
            before_sha256,
            after_sha256,
        } => {
            assert_eq!(before_sha256, sha256_hex(&original));
            assert_eq!(after_sha256, sha256_hex(&after));
        }
        WriteOutcome::Unchanged => panic!("a prepend always changes the file"),
    }

    // The result is now a readable node, and its body is the old file.
    let (_, _, body_start) = block(&after);
    assert_eq!(&after[body_start..], &original[..]);
    let node = parse_ok(&front_matter(&after));
    assert_eq!(node.node_id, "plans-repository");
    assert!(matches!(node.status, Status::Abandoned));
    assert!(node.status.is_closed());
    assert_eq!(node.superseded_by.as_deref(), Some("dev-plans"));
}

#[test]
fn l1_10_prepend_refuses_a_file_that_changed_since_it_was_read() {
    let (_dir, path) = temp_copy("no-front-matter.md");
    let stale = sha256_hex(&fs::read(&path).unwrap());
    let mut theirs = fs::read(&path).unwrap();
    theirs.extend_from_slice(b"\nAdded by someone else.\n");
    fs::write(&path, &theirs).unwrap();

    match err(
        prepend_front_matter(&path, &stale, LEGACY_BLOCK),
        "stale prepend",
    ) {
        WriteError::Conflict { path: p } => assert_eq!(p, path),
        other => panic!("expected Conflict, got {}", kind(&other)),
    }
    assert_eq!(fs::read(&path).unwrap(), theirs);
}

#[test]
fn l1_10_create_node_file_writes_the_fenced_block_then_the_body() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("apple-watch.md");
    let fm = "node_id: apple-watch\ntitle: Apple Watch companion\ngrain: goal\nstatus: framing\n\
              parent_id: null\ncreated: 2026-12-22\nupdated: 2026-12-22\n";
    let body = "# Apple Watch companion\n\nNew PRD.\n";

    ok(create_node_file(&path, fm, body), "create_node_file");

    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes, format!("---\n{fm}---\n{body}").into_bytes());
    assert_eq!(front_matter(&bytes), fm);
    assert_eq!(parse_ok(&front_matter(&bytes)).node_id, "apple-watch");
}

#[test]
fn l1_10_create_node_file_creates_missing_parent_directories() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("docs/prds/apple-watch/nodes/pairing.md");
    ok(
        create_node_file(&path, "node_id: x\ntitle: X\n", "body\n"),
        "create with missing parents",
    );
    assert!(path.is_file());
}

#[test]
fn l1_10_create_node_file_refuses_an_existing_path_and_leaves_it_alone() {
    let (dir, path) = temp_copy("root.md");
    let before = fs::read(&path).unwrap();

    match err(
        create_node_file(&path, "node_id: clobber\n", "body\n"),
        "create over existing",
    ) {
        WriteError::Exists { path: p } => assert_eq!(p, path),
        other => panic!("expected Exists, got {}", kind(&other)),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(dir_names(dir.path()), vec!["root.md"]);
}

// ── L1-11: the history log ──────────────────────────────────────────────────

fn entry(node_id: &str, seq: usize) -> HistoryEntry {
    HistoryEntry {
        at: format!("2026-12-21T{:02}:{:02}:00-06:00", 8 + seq / 60, seq % 60),
        node_id: node_id.to_string(),
        by: "framer".to_string(),
        change: format!("change-{seq}"),
        reason: None,
        forced: None,
    }
}

fn changes(entries: &[HistoryEntry]) -> Vec<String> {
    entries.iter().map(|e| e.change.clone()).collect()
}

fn expected_changes(range: impl Iterator<Item = usize>) -> Vec<String> {
    range.map(|i| format!("change-{i}")).collect()
}

#[test]
fn l1_11_recent_returns_the_newest_entries_for_one_node_newest_first() {
    let dir = TempDir::new().unwrap();
    let log = HistoryLog::open(dir.path()).unwrap();
    for seq in 0..25 {
        log.append(&entry("apple-watch", seq)).unwrap();
        log.append(&entry("other-node", 100 + seq)).unwrap();
    }

    let recent = log.recent("apple-watch", 20);
    assert_eq!(recent.len(), 20);
    assert!(recent.iter().all(|e| e.node_id == "apple-watch"));
    assert_eq!(changes(&recent), expected_changes((5..25).rev()));

    assert_eq!(
        changes(&log.recent("apple-watch", 3)),
        expected_changes((22..25).rev())
    );
    assert!(log.recent("never-seen", 20).is_empty());
}

#[test]
fn l1_11_entries_round_trip_their_optional_fields_and_survive_reopening() {
    let dir = TempDir::new().unwrap();
    {
        let log = HistoryLog::open(dir.path()).unwrap();
        let mut forced = entry("apple-watch", 1);
        forced.reason = Some("the operator overrode the block".to_string());
        forced.forced = Some(true);
        log.append(&forced).unwrap();
        log.append(&entry("apple-watch", 2)).unwrap();
    }

    let log = HistoryLog::open(dir.path()).unwrap();
    let recent = log.recent("apple-watch", 10);
    assert_eq!(changes(&recent), vec!["change-2", "change-1"]);
    assert!(recent[0].reason.is_none());
    assert!(recent[0].forced.is_none());
    assert_eq!(
        recent[1].reason.as_deref(),
        Some("the operator overrode the block")
    );
    assert_eq!(recent[1].forced, Some(true));
    assert_eq!(recent[1].by, "framer");
    assert_eq!(recent[1].at, "2026-12-21T08:01:00-06:00");
}

#[test]
fn l1_11_the_log_is_one_json_object_per_line_in_history_jsonl() {
    let dir = TempDir::new().unwrap();
    let log = HistoryLog::open(dir.path()).unwrap();
    log.append(&entry("apple-watch", 1)).unwrap();
    log.append(&entry("apple-watch", 2)).unwrap();

    let text = fs::read_to_string(dir.path().join("history.jsonl")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    for line in lines {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["node_id"], "apple-watch");
    }
}

#[test]
fn l1_11_malformed_lines_are_skipped() {
    let dir = TempDir::new().unwrap();
    let good = |seq: usize| {
        serde_json::to_string(&serde_json::json!({
            "at": format!("2026-12-21T09:{seq:02}:00-06:00"),
            "node_id": "apple-watch",
            "by": "framer",
            "change": format!("change-{seq}"),
            "reason": null,
            "forced": null,
        }))
        .unwrap()
    };
    let content = format!(
        "{}\nthis is not json\n{{\"half\": \n\n{}\n",
        good(1),
        good(2)
    );
    fs::write(dir.path().join("history.jsonl"), content).unwrap();

    let log = HistoryLog::open(dir.path()).unwrap();
    assert_eq!(
        changes(&log.recent("apple-watch", 10)),
        vec!["change-2", "change-1"]
    );

    // Appending after a damaged line still works.
    log.append(&entry("apple-watch", 3)).unwrap();
    assert_eq!(
        changes(&log.recent("apple-watch", 10)),
        vec!["change-3", "change-2", "change-1"]
    );
}

#[test]
fn l1_11_compaction_keeps_the_newest_twenty_entries_per_node() {
    let dir = TempDir::new().unwrap();
    {
        // Default limit (4 MB): nothing is compacted while seeding.
        let log = HistoryLog::open(dir.path()).unwrap();
        for seq in 0..60 {
            log.append(&entry("busy-node", seq)).unwrap();
        }
        for seq in 100..105 {
            log.append(&entry("quiet-node", seq)).unwrap();
        }
    }
    let size_before = fs::metadata(dir.path().join("history.jsonl"))
        .unwrap()
        .len();

    // Reopen with a limit far below the current size; the next append compacts.
    let log = HistoryLog::open_with_limit(dir.path(), 1_000).unwrap();
    log.append(&entry("fresh-node", 200)).unwrap();

    assert_eq!(
        changes(&log.recent("busy-node", 100)),
        expected_changes((40..60).rev()),
        "busy node keeps exactly its newest 20"
    );
    assert_eq!(
        changes(&log.recent("quiet-node", 100)),
        expected_changes((100..105).rev()),
        "a quiet node keeps everything it has"
    );
    assert_eq!(changes(&log.recent("fresh-node", 100)), vec!["change-200"]);

    let size_after = fs::metadata(dir.path().join("history.jsonl"))
        .unwrap()
        .len();
    assert!(size_after < size_before, "compaction must shrink the file");
}

#[test]
fn l1_11_a_small_limit_keeps_the_file_bounded_while_the_newest_entries_stay_readable() {
    let dir = TempDir::new().unwrap();
    let log = HistoryLog::open_with_limit(dir.path(), 4_000).unwrap();
    for seq in 0..120 {
        log.append(&entry("busy-node", seq)).unwrap();
    }

    let lines = fs::read_to_string(dir.path().join("history.jsonl"))
        .unwrap()
        .lines()
        .count();
    assert!(lines < 120, "file was never compacted ({lines} lines)");
    assert_eq!(
        changes(&log.recent("busy-node", 20)),
        expected_changes((100..120).rev())
    );
}

// ── L1-12: Central-time dates ───────────────────────────────────────────────

fn utc(y: i32, m: u32, day: u32, h: u32, min: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, day, h, min, sec).unwrap()
}

#[test]
fn l1_12_late_evening_in_chicago_is_still_yesterday_in_utc_terms() {
    // 03:30 UTC on Dec 22 is 21:30 CST on Dec 21.
    let now = utc(2026, 12, 22, 3, 30, 0);
    assert_eq!(today_central(now), d(2026, 12, 21));
    let stamp = rfc3339_central(now);
    assert!(stamp.starts_with("2026-12-21T21:30:00"), "{stamp}");
    assert!(stamp.ends_with("-06:00"), "{stamp}");
}

#[test]
fn l1_12_the_date_rolls_over_at_midnight_central_not_midnight_utc() {
    assert_eq!(today_central(utc(2026, 12, 22, 5, 59, 59)), d(2026, 12, 21));
    assert_eq!(today_central(utc(2026, 12, 22, 6, 0, 0)), d(2026, 12, 22));
}

#[test]
fn l1_12_summer_time_uses_a_minus_five_offset() {
    // 04:30 UTC on Jul 1 is 23:30 CDT on Jun 30.
    let now = utc(2026, 7, 1, 4, 30, 0);
    assert_eq!(today_central(now), d(2026, 6, 30));
    let stamp = rfc3339_central(now);
    assert!(stamp.starts_with("2026-06-30T23:30:00"), "{stamp}");
    assert!(stamp.ends_with("-05:00"), "{stamp}");
}

#[test]
fn l1_12_a_fixed_clock_always_returns_its_instant() {
    let instant = utc(2026, 12, 22, 3, 30, 0);
    let clock = FixedClock(instant);
    assert_eq!(clock.now(), instant);
    assert_eq!(clock.now(), instant);
}

#[test]
fn l1_12_the_system_clock_tells_the_current_time() {
    let before = Utc::now();
    let now = SystemClock.now();
    let after = Utc::now();
    assert!(now >= before - chrono::Duration::seconds(1));
    assert!(now <= after + chrono::Duration::seconds(1));
}
