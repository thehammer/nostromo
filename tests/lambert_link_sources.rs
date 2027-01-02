//! Lambert slice L2: the link sources.
//!
//! Four read-only or append-only sources Lambert links work through, observed
//! from the outside:
//!
//! * `JobHistory`: Mother's job records (live and archived) and their plan
//!   copies, read from Mother's on-disk layout (L2-1 .. L2-3). The static
//!   fixture tree is `tests/fixtures/lambert/mother_root/`; a test that mutates
//!   the tree copies it into a temp dir first.
//! * `FingerprintCache`: what a plan file says it is (L2-4).
//! * `PlanSourceLedger`, written by `mother.enqueue_job` over the daemon-hosted
//!   MCP socket (L2-5).
//! * `PrRef` and `PrStateCache`: a PR link, and the PR's state from GitHub
//!   through the one small GraphQL query (L2-6 .. L2-9). GitHub is a wiremock.
//!
//! Fixture jobs (`tests/fixtures/lambert/mother_root/`):
//!
//! | id           | where            | notes                                   |
//! |--------------|------------------|-----------------------------------------|
//! | job-live-1   | jobs/            | running; plan copy with `Node: demo.task-a` |
//! | job-live-2   | jobs/            | `retry_count: 1`; plan copy, no node    |
//! | job-live-3   | jobs/            | `escalation_count: 1`; no plan copy     |
//! | job-arch-1   | archive/2026-11/ | plan copy with `Node: demo.task-a`      |
//! | job-arch-2   | archive/2026-11/ | `plan_source` string; plan copy, no node |
//! | job-arch-3   | archive/2026-12/ | plan copy, no node                      |
//! | job-arch-4   | archive/2026-12/ | no plan copy                            |
//!
//! plus `jobs/garbage.json`, which is not JSON.
//!
//! `MOTHER_BIN` is process-global: the one test group that sets it runs under
//! `ENV_LOCK`. Nothing here touches `~/.mother` or `~/.nostromo`.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use lambert_core::clock::FixedClock;
use lambert_core::engine::{Engine, EngineConfig};
use nostromo::approvals::guard::ProcessTable;
use nostromo::config::{Config, LambertConfig};
use nostromo::data::authored_prs::github::{pr_state_query, Api, Target};
use nostromo::data::pr_states::{Landed, PrRef, PrState, PrStateCache};
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::SessionManager;
use nostromo::lambert_host::{Availability, LambertHost};
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, DaemonSources, McpServer, McpSharedState, PerriDaemonState};
use nostromo::mother::history::{HistoricJob, JobHistory};
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::plan_sources::PlanSourceLedger;
use nostromo::mother::JobsFeed;
use nostromo::terminal::offers::OfferCaller;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// A guard against a hung test, not a bound on how fast anything must be.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// `MOTHER_BIN` is process-global.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ═════════════════════════════════════════════════════════════════════════════
// fixtures and small helpers
// ═════════════════════════════════════════════════════════════════════════════

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lambert/mother_root")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// A private, mutable copy of the fixture tree.
fn mutable_root() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("mother");
    copy_tree(&fixture_root(), &root);
    (dir, root)
}

const LIVE_IDS: [&str; 3] = ["job-live-1", "job-live-2", "job-live-3"];
const ARCHIVED_IDS: [&str; 4] = ["job-arch-1", "job-arch-2", "job-arch-3", "job-arch-4"];

fn by_id(jobs: &[HistoricJob], id: &str) -> HistoricJob {
    jobs.iter()
        .find(|j| j.job.id == id)
        .unwrap_or_else(|| panic!("no job {id} in the snapshot"))
        .clone()
}

fn write_file(dir: &Path, name: &str, content: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, content).unwrap();
    p
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-1  JobHistory::all reads live and archived records
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn all_returns_every_decodable_live_and_archived_record_and_counts_the_garbage_file_as_skipped() {
    let snap = JobHistory::new(fixture_root()).all();

    let ids: BTreeSet<&str> = snap.jobs.iter().map(|j| j.job.id.as_str()).collect();
    let want: BTreeSet<&str> = LIVE_IDS
        .iter()
        .chain(ARCHIVED_IDS.iter())
        .copied()
        .collect();
    assert_eq!(ids, want);
    assert_eq!(snap.jobs.len(), want.len(), "no record appears twice");
    assert_eq!(
        snap.skipped, 1,
        "the one garbage file is skipped, not fatal, and not counted as a job"
    );
}

#[test]
fn all_marks_records_from_the_archive_as_archived_and_live_ones_as_not() {
    let snap = JobHistory::new(fixture_root()).all();

    for id in LIVE_IDS {
        assert!(!by_id(&snap.jobs, id).archived, "{id} is live");
    }
    for id in ARCHIVED_IDS {
        assert!(by_id(&snap.jobs, id).archived, "{id} is archived");
    }
}

#[test]
fn all_carries_the_job_record_fields() {
    let snap = JobHistory::new(fixture_root()).all();

    let live = by_id(&snap.jobs, "job-live-1");
    assert_eq!(live.job.title, "Add the widget cache");
    assert_eq!(live.job.repo, "demo");
    assert_eq!(live.job.state, "running");
    assert!(live.job.created_at.is_some());
    assert!(live.job.started_at.is_some());
    assert!(live.job.finished_at.is_none());

    let merged = by_id(&snap.jobs, "job-arch-1");
    assert_eq!(merged.job.state, "merged");
    assert_eq!(
        merged.job.pr_url.as_deref(),
        Some("https://github.com/o/r/pull/101")
    );
    assert!(merged.job.finished_at.is_some());
}

#[test]
fn all_reads_retry_and_escalation_counts_defaulting_to_zero() {
    let snap = JobHistory::new(fixture_root()).all();

    let retried = by_id(&snap.jobs, "job-live-2");
    assert_eq!((retried.retry_count, retried.escalation_count), (1, 0));

    let escalated = by_id(&snap.jobs, "job-live-3");
    assert_eq!((escalated.retry_count, escalated.escalation_count), (0, 1));

    for id in ["job-live-1", "job-arch-1", "job-arch-4"] {
        let j = by_id(&snap.jobs, id);
        assert_eq!((j.retry_count, j.escalation_count), (0, 0), "{id}");
    }
}

#[test]
fn all_reads_plan_source_when_the_record_has_one_and_none_otherwise() {
    let snap = JobHistory::new(fixture_root()).all();

    assert_eq!(
        by_id(&snap.jobs, "job-arch-2").plan_source.as_deref(),
        Some("/Users/someone/plans/config-loader.md")
    );
    for id in [
        "job-live-1",
        "job-live-2",
        "job-live-3",
        "job-arch-1",
        "job-arch-3",
    ] {
        assert_eq!(by_id(&snap.jobs, id).plan_source, None, "{id}");
    }
}

#[test]
fn all_finds_the_plan_copy_from_mothers_layout_and_none_when_there_is_no_copy() {
    let root = fixture_root();
    let snap = JobHistory::new(&root).all();

    // The path in the record (`plan_path`, an absolute path that does not exist
    // here) is not what the copy is found by.
    let expected = [
        ("job-live-1", Some("events/job-live-1-plan.md")),
        ("job-live-2", Some("events/job-live-2-plan.md")),
        ("job-live-3", None),
        ("job-arch-1", Some("archive/2026-11/job-arch-1.plan.md")),
        ("job-arch-2", Some("archive/2026-11/job-arch-2.plan.md")),
        ("job-arch-3", Some("archive/2026-12/job-arch-3.plan.md")),
        ("job-arch-4", None),
    ];
    for (id, copy) in expected {
        let got = by_id(&snap.jobs, id).plan_copy;
        match copy {
            Some(rel) => {
                let got = got.unwrap_or_else(|| panic!("{id} should have a plan copy"));
                assert!(got.is_file(), "{id}: {got:?} is not a file");
                assert!(got.ends_with(rel), "{id}: {got:?} should end with {rel}");
            }
            None => assert_eq!(got, None, "{id} has no copy"),
        }
    }
}

#[test]
fn a_root_that_does_not_exist_yields_an_empty_history() {
    let dir = TempDir::new().unwrap();
    let snap = JobHistory::new(dir.path().join("no-such-mother")).all();

    assert!(snap.jobs.is_empty());
    assert_eq!(snap.skipped, 0);
}

#[test]
fn a_live_record_that_changes_is_read_again_and_a_new_record_appears() {
    let (_dir, root) = mutable_root();
    let history = JobHistory::new(&root);
    let first = history.all();
    assert_eq!(by_id(&first.jobs, "job-live-1").job.state, "running");
    assert_eq!(first.jobs.len(), 7);

    std::fs::write(
        root.join("jobs/job-live-1.json"),
        r#"{"id":"job-live-1","title":"Add the widget cache","repo":"demo","state":"merged","created_at":"2026-12-20T09:00:00Z","started_at":"2026-12-20T09:05:00Z","finished_at":"2026-12-22T11:00:00Z","plan_path":"/tmp/plans/widget-cache.md","pr_url":"https://github.com/o/r/pull/200"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("jobs/job-live-9.json"),
        r#"{"id":"job-live-9","title":"Newcomer","repo":"demo","state":"queued","created_at":"2026-12-22T12:00:00Z","plan_path":"/tmp/plans/new.md"}"#,
    )
    .unwrap();

    let second = history.all();
    let changed = by_id(&second.jobs, "job-live-1");
    assert_eq!(changed.job.state, "merged");
    assert_eq!(
        changed.job.pr_url.as_deref(),
        Some("https://github.com/o/r/pull/200")
    );
    assert_eq!(by_id(&second.jobs, "job-live-9").job.state, "queued");
    assert_eq!(second.jobs.len(), 8);
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-2  archived records are decoded once
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn archived_records_are_decoded_once_however_many_times_all_is_called() {
    let history = JobHistory::new(fixture_root());

    history.all();
    assert_eq!(history.archived_decodes(), ARCHIVED_IDS.len());

    history.all();
    assert_eq!(
        history.archived_decodes(),
        ARCHIVED_IDS.len(),
        "the second all() must not decode an archived record again"
    );
}

#[test]
fn archived_records_are_not_decoded_before_anyone_asks() {
    let history = JobHistory::new(fixture_root());
    assert_eq!(history.archived_decodes(), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-3  find
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn find_returns_a_live_job_with_its_plan_copy() {
    let found = JobHistory::new(fixture_root())
        .find("job-live-1")
        .expect("job-live-1 is in the history");

    assert_eq!(found.job.id, "job-live-1");
    assert!(!found.archived);
    assert!(found
        .plan_copy
        .expect("a plan copy")
        .ends_with("events/job-live-1-plan.md"));
}

#[test]
fn find_returns_an_archived_job_with_its_counts_source_and_plan_copy() {
    let history = JobHistory::new(fixture_root());

    let arch = history.find("job-arch-2").expect("job-arch-2 is archived");
    assert!(arch.archived);
    assert_eq!(arch.job.state, "merged");
    assert_eq!(
        arch.plan_source.as_deref(),
        Some("/Users/someone/plans/config-loader.md")
    );
    assert!(arch
        .plan_copy
        .expect("a plan copy")
        .ends_with("archive/2026-11/job-arch-2.plan.md"));

    let retried = history.find("job-live-2").expect("job-live-2 is live");
    assert_eq!(retried.retry_count, 1);
    let escalated = history.find("job-live-3").expect("job-live-3 is live");
    assert_eq!(escalated.escalation_count, 1);
    assert_eq!(escalated.plan_copy, None);
}

#[test]
fn find_returns_none_for_an_unknown_id_an_undecodable_record_and_things_that_are_not_ids() {
    let history = JobHistory::new(fixture_root());

    assert!(history.find("job-nope").is_none());
    assert!(history.find("garbage").is_none(), "an undecodable record");
    assert!(history.find("").is_none());
    assert!(
        history.find("../jobs/job-live-1").is_none(),
        "an id is not a path"
    );
    assert!(history.find("archive/2026-11/job-arch-1").is_none());
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-4  plan fingerprints
// ═════════════════════════════════════════════════════════════════════════════

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_plan_fingerprint_carries_the_sha256_of_the_files_bytes() {
    let dir = TempDir::new().unwrap();
    let p = write_file(dir.path(), "abc.md", "abc");

    let fp = FingerprintCache::default().of(&p).expect("a readable file");

    // The FIPS 180 test vector for "abc".
    assert_eq!(
        hex(&fp.sha256),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn equal_bytes_give_equal_sha_wherever_the_file_lives_and_different_bytes_do_not() {
    let dir = TempDir::new().unwrap();
    let a = write_file(dir.path(), "a.md", "# Same\n\nNode: demo.x\n");
    let b = write_file(dir.path(), "b.md", "# Same\n\nNode: demo.x\n");
    let c = write_file(dir.path(), "c.md", "# Same\n\nNode: demo.y\n");
    let cache = FingerprintCache::default();

    let (fa, fb, fc) = (
        cache.of(&a).unwrap(),
        cache.of(&b).unwrap(),
        cache.of(&c).unwrap(),
    );

    assert_eq!(fa.sha256, fb.sha256);
    assert_ne!(fa.sha256, fc.sha256);
}

#[test]
fn the_first_heading_is_the_first_hash_line_with_its_marker_dropped() {
    let dir = TempDir::new().unwrap();
    let cache = FingerprintCache::default();

    let p = write_file(
        dir.path(),
        "h.md",
        "Some preamble\n\n# Add the widget cache\n\n## Not this one\n\n# Nor this one\n",
    );
    assert_eq!(
        cache.of(&p).unwrap().first_heading.as_deref(),
        Some("Add the widget cache")
    );

    let q = write_file(
        dir.path(),
        "none.md",
        "No headings here.\n## only a sub heading\n",
    );
    assert_eq!(cache.of(&q).unwrap().first_heading, None);
}

#[test]
fn node_ids_are_the_node_lines_in_order_without_duplicates() {
    let dir = TempDir::new().unwrap();
    let p = write_file(
        dir.path(),
        "n.md",
        "# Title\n\nNode: demo.task-a\nNode: other-2.x\nNode: demo.task-a\nNode:   spaced.out  \n",
    );

    let fp = FingerprintCache::default().of(&p).unwrap();

    assert_eq!(fp.node_ids, vec!["demo.task-a", "other-2.x", "spaced.out"]);
}

#[test]
fn lines_that_are_not_node_ids_are_not_node_ids() {
    let dir = TempDir::new().unwrap();
    let p = write_file(
        dir.path(),
        "bad.md",
        "# Title\n\
         Node: Upper.Case\n\
         Node: -leading-dash\n\
         Node: two words\n\
         Node: under_score\n\
         Node:\n\
         Nodes: demo.plural\n\
         node: demo.lowercase-key\n\
         \x20 Node: demo.indented\n\
         See Node: demo.midline\n",
    );

    let fp = FingerprintCache::default().of(&p).unwrap();

    assert!(fp.node_ids.is_empty(), "got {:?}", fp.node_ids);
}

#[test]
fn only_the_first_forty_lines_are_searched_for_node_ids() {
    let dir = TempDir::new().unwrap();
    let cache = FingerprintCache::default();
    let filler = |n: usize| (1..=n).map(|i| format!("filler {i}\n")).collect::<String>();

    // `Node:` is line 40: in.
    let on_40 = write_file(
        dir.path(),
        "on40.md",
        &format!("{}Node: demo.on-40\nafter\n", filler(39)),
    );
    assert_eq!(cache.of(&on_40).unwrap().node_ids, vec!["demo.on-40"]);

    // `Node:` is line 41: out.
    let on_41 = write_file(
        dir.path(),
        "on41.md",
        &format!("{}Node: demo.on-41\nafter\n", filler(40)),
    );
    assert!(cache.of(&on_41).unwrap().node_ids.is_empty());

    // An early node counts and a late one does not.
    let both = write_file(
        dir.path(),
        "both.md",
        &format!("# T\nNode: demo.early\n{}Node: demo.late\n", filler(60)),
    );
    assert_eq!(cache.of(&both).unwrap().node_ids, vec!["demo.early"]);
}

#[test]
fn a_file_that_cannot_be_read_has_no_fingerprint() {
    let dir = TempDir::new().unwrap();
    let cache = FingerprintCache::default();

    assert!(cache.of(&dir.path().join("missing.md")).is_none());
    assert!(
        cache.of(dir.path()).is_none(),
        "a directory is not a plan file"
    );
}

#[test]
fn a_fingerprint_follows_the_file_when_its_content_changes() {
    let dir = TempDir::new().unwrap();
    let p = write_file(dir.path(), "p.md", "# First\nNode: demo.one\n");
    let cache = FingerprintCache::default();

    let before = cache.of(&p).unwrap();
    assert_eq!(
        cache.of(&p).unwrap(),
        before,
        "the same file reads the same"
    );

    std::fs::write(
        &p,
        "# Second, and a good deal longer\nNode: demo.two\nNode: demo.three\n",
    )
    .unwrap();
    let after = cache.of(&p).unwrap();

    assert_ne!(after.sha256, before.sha256);
    assert_eq!(
        after.first_heading.as_deref(),
        Some("Second, and a good deal longer")
    );
    assert_eq!(after.node_ids, vec!["demo.two", "demo.three"]);
}

#[test]
fn the_fixture_plan_copies_for_task_a_carry_demo_task_a_and_the_others_carry_no_node() {
    let root = fixture_root();
    let cache = FingerprintCache::default();

    for rel in [
        "events/job-live-1-plan.md",
        "archive/2026-11/job-arch-1.plan.md",
    ] {
        let fp = cache.of(&root.join(rel)).unwrap_or_else(|| panic!("{rel}"));
        assert_eq!(fp.node_ids, vec!["demo.task-a"], "{rel}");
        assert!(fp.first_heading.is_some(), "{rel}");
    }
    for rel in [
        "events/job-live-2-plan.md",
        "archive/2026-11/job-arch-2.plan.md",
        "archive/2026-12/job-arch-3.plan.md",
    ] {
        let fp = cache.of(&root.join(rel)).unwrap_or_else(|| panic!("{rel}"));
        assert!(fp.node_ids.is_empty(), "{rel}");
    }
    assert_eq!(
        cache
            .of(&root.join("archive/2026-11/job-arch-1.plan.md"))
            .unwrap()
            .first_heading
            .as_deref(),
        Some("Ship the demo task A")
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-5  the enqueue ledger
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_ledger_returns_the_plan_path_recorded_for_a_job_and_none_for_others() {
    let dir = TempDir::new().unwrap();
    let ledger = PlanSourceLedger::open(dir.path());

    assert_eq!(ledger.get("job1"), None);
    ledger.record("job1", Path::new("/plans/one.md")).unwrap();
    ledger.record("job2", Path::new("/plans/two.md")).unwrap();

    assert_eq!(ledger.get("job1"), Some(PathBuf::from("/plans/one.md")));
    assert_eq!(ledger.get("job2"), Some(PathBuf::from("/plans/two.md")));
    assert_eq!(ledger.get("job3"), None);
}

#[test]
fn the_ledger_survives_a_reopen_and_lives_in_job_plan_sources_jsonl() {
    let dir = TempDir::new().unwrap();
    {
        let ledger = PlanSourceLedger::open(dir.path());
        ledger.record("job1", Path::new("/plans/one.md")).unwrap();
        ledger.record("job2", Path::new("/plans/two.md")).unwrap();
    }

    let file = dir.path().join("job-plan-sources.jsonl");
    let text = std::fs::read_to_string(&file).expect("the ledger file");
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "one JSON line per job");
    for l in lines {
        serde_json::from_str::<Value>(l).expect("each line is JSON");
    }

    let reopened = PlanSourceLedger::open(dir.path());
    assert_eq!(reopened.get("job1"), Some(PathBuf::from("/plans/one.md")));
    assert_eq!(reopened.get("job2"), Some(PathBuf::from("/plans/two.md")));
}

// ── a daemon-hosted MCP server with a fake `mother` ─────────────────────────

/// `add` mints `job1`, `job2`, ... and prints the id; `list` prints every
/// minted job. When a `fail` file exists, `add` exits 1 before minting.
const FAKE_MOTHER: &str = r#"#!/bin/sh
here="$(dirname "$0")"
sub="$1"
[ $# -gt 0 ] && shift
case "$sub" in
  add)
    for a in "$@"; do
      if [ "$a" = "--help" ]; then echo "add: unknown flag: --help" >&2; exit 2; fi
    done
    if [ -e "$here/fail" ]; then echo "add: boom" >&2; exit 1; fi
    n=$(wc -l < "$here/ids" | tr -d ' ')
    n=$((n+1))
    echo "job$n" >> "$here/ids"
    echo "job$n" ;;
  list)
    printf '['
    first=1
    while IFS= read -r id; do
      [ $first = 1 ] || printf ','
      first=0
      printf '{"id":"%s","state":"queued","title":"Fake title"}' "$id"
    done < "$here/ids"
    printf ']\n' ;;
  *) echo "mother: unknown command: $sub" >&2; exit 2 ;;
esac
exit 0
"#;

struct Rig {
    _server: McpServer,
    state: McpSharedState,
    socket: PathBuf,
    mother_dir: PathBuf,
    saved_mother_bin: Option<std::ffi::OsString>,
    dir: TempDir,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Rig {
    /// A daemon-hosted MCP server. `plan_sources` is set on the state before it
    /// is served (`None` is what a state starts with).
    async fn new(plan_sources: Option<Arc<PlanSourceLedger>>) -> Rig {
        let guard = ENV_LOCK.lock().await;
        let dir = TempDir::new().unwrap();

        let mother_dir = dir.path().join("fake-mother");
        std::fs::create_dir_all(&mother_dir).unwrap();
        let script = mother_dir.join("mother");
        std::fs::write(&script, FAKE_MOTHER).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(mother_dir.join("ids"), "").unwrap();
        let saved_mother_bin = std::env::var_os("MOTHER_BIN");
        std::env::set_var("MOTHER_BIN", &script);

        let manager = SessionManager::with_store_path(dir.path().join("sessions.json"));
        let mgr = Arc::new(Mutex::new(manager));
        let (tx, _rx) = broadcast::channel::<ServerMsg>(64);
        let backend = DaemonMcpBackend {
            pane_registry: Arc::new(Mutex::new(PaneRegistry::with_store_path(
                dir.path().join("panes.json"),
            ))),
            session_mgr: Arc::clone(&mgr),
            broadcast_tx: tx,
            perri: PerriDaemonState {
                state_dir: Some(dir.path().join("perri-state")),
                pr_refresh_tx: None,
                queue_refresh_tx: None,
                selected_index: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                settle_timeout: Duration::from_millis(100),
            },
            decisions: Arc::new(Mutex::new(
                nostromo::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        let (_queue_tx, queue_rx) = watch::channel(None);
        let (pr_tx, pr_rx) = watch::channel(nostromo::data::perri_pr::no_prs());
        let (_mailbox_tx, mailbox_rx) = watch::channel(None);
        let (_calendar_tx, calendar_rx) = watch::channel(None);
        let (_todos_tx, todos_rx) = watch::channel(None);
        // A dropped sender is a verdict: keep them for the process.
        std::mem::forget(pr_tx);
        std::mem::forget(_queue_tx);
        std::mem::forget(_mailbox_tx);
        std::mem::forget(_calendar_tx);
        std::mem::forget(_todos_tx);
        let mut state = McpSharedState::for_daemon_with_sources(
            backend,
            DaemonSources {
                perri_queue_rx: queue_rx,
                perri_pr_rx: pr_rx,
                mother: JobsFeed::new(),
                fred_mailbox_rx: mailbox_rx,
                fred_calendar_rx: calendar_rx,
                teri_todos_rx: todos_rx,
                work_hub: None,
                huey: None,
                huey_rx: watch::channel(nostromo::huey::HueyView::default()).1,
                enabled_agents: nostromo::agents::EnabledAgents::all(),
            },
        );
        assert!(
            state.plan_sources.is_none(),
            "a state starts without a plan-source ledger"
        );
        state.plan_sources = plan_sources;
        let socket = dir.path().join("mcp.sock");
        let server = McpServer::bind(socket.clone(), state.clone())
            .await
            .expect("the MCP server binds");
        Rig {
            _server: server,
            state,
            socket,
            mother_dir,
            saved_mother_bin,
            dir,
            _guard: guard,
        }
    }

    fn plan(&self, name: &str) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, "# plan\n").unwrap();
        p
    }

    /// `mother add` calls that queued a job.
    fn queued_ids(&self) -> Vec<String> {
        std::fs::read_to_string(self.mother_dir.join("ids"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    async fn enqueue(&self, plan: &Path) -> Value {
        let stream = UnixStream::connect(&self.socket).await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        send(&mut w, &json!({"type":"hello","pty_id":""})).await;
        send(
            &mut w,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                    "params":{"protocolVersion":"2024-11-05","capabilities":{},
                              "clientInfo":{"name":"t","version":"0"}}}),
        )
        .await;
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();

        send(
            &mut w,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                    "params":{"name":"mother.enqueue_job",
                              "arguments":{"plan_path":plan,"repo":"nostromo","branch":"feat/x"}}}),
        )
        .await;
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, reader.read_line(&mut line))
            .await
            .expect("mother.enqueue_job never answered")
            .unwrap();
        let resp: Value = serde_json::from_str(line.trim()).expect("response is JSON");
        assert!(resp.get("error").is_none(), "JSON-RPC error: {resp}");
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).expect("tool content should be JSON")
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        match self.saved_mother_bin.take() {
            Some(v) => std::env::set_var("MOTHER_BIN", v),
            None => std::env::remove_var("MOTHER_BIN"),
        }
    }
}

async fn send<W: AsyncWriteExt + Unpin>(w: &mut W, v: &Value) {
    let mut bytes = serde_json::to_vec(v).unwrap();
    bytes.push(b'\n');
    w.write_all(&bytes).await.unwrap();
}

#[tokio::test]
async fn enqueue_job_records_the_job_id_and_plan_file_in_the_ledger() {
    let ledger_dir = TempDir::new().unwrap();
    let ledger = Arc::new(PlanSourceLedger::open(ledger_dir.path()));
    let rig = Rig::new(Some(Arc::clone(&ledger))).await;
    let plan = rig.plan("my-plan.md");
    // plan_sources canonicalizes stored paths (/tmp -> /private/tmp on macOS).
    let plan_canon = plan.canonicalize().unwrap_or_else(|_| plan.clone());

    let res = rig.enqueue(&plan).await;

    assert_eq!(res["id"], "job1", "{res}");
    assert_eq!(ledger.get("job1"), Some(plan_canon.clone()));
    // And it is on disk for the next reader.
    assert_eq!(
        PlanSourceLedger::open(ledger_dir.path()).get("job1"),
        Some(plan_canon)
    );
}

#[tokio::test]
async fn each_enqueued_job_gets_its_own_plan_in_the_ledger() {
    let ledger_dir = TempDir::new().unwrap();
    let ledger = Arc::new(PlanSourceLedger::open(ledger_dir.path()));
    let rig = Rig::new(Some(Arc::clone(&ledger))).await;
    let (one, two) = (rig.plan("one.md"), rig.plan("two.md"));
    let canon = |p: &std::path::PathBuf| p.canonicalize().unwrap_or_else(|_| p.clone());
    let (one_canon, two_canon) = (canon(&one), canon(&two));

    let r1 = rig.enqueue(&one).await;
    let r2 = rig.enqueue(&two).await;

    assert_eq!(
        (r1["id"].as_str(), r2["id"].as_str()),
        (Some("job1"), Some("job2"))
    );
    assert_eq!(ledger.get("job1"), Some(one_canon));
    assert_eq!(ledger.get("job2"), Some(two_canon));
}

#[tokio::test]
async fn enqueue_job_without_a_ledger_still_succeeds() {
    let rig = Rig::new(None).await;
    assert!(rig.state.plan_sources.is_none());
    let plan = rig.plan("p.md");

    let res = rig.enqueue(&plan).await;

    assert_eq!(res["id"], "job1", "{res}");
    assert!(res.get("error").is_none(), "{res}");
    assert_eq!(rig.queued_ids(), vec!["job1"]);
}

#[tokio::test]
async fn enqueue_job_still_succeeds_when_the_ledger_cannot_be_written() {
    let ledger_dir = TempDir::new().unwrap();
    let ledger = Arc::new(PlanSourceLedger::open(ledger_dir.path()));
    // Whatever the ledger keeps its records in is now something it cannot
    // append to (a directory stands where the file would be).
    let file = ledger_dir.path().join("job-plan-sources.jsonl");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir(&file).unwrap();
    let rig = Rig::new(Some(Arc::clone(&ledger))).await;
    let plan = rig.plan("p.md");

    let res = rig.enqueue(&plan).await;

    assert_eq!(
        res["id"], "job1",
        "an unwritable ledger must not fail the enqueue: {res}"
    );
    assert!(res.get("error").is_none(), "{res}");
    assert_eq!(rig.queued_ids(), vec!["job1"]);
    assert_eq!(ledger.get("job1"), None);
}

#[tokio::test]
async fn a_failed_enqueue_records_nothing_in_the_ledger() {
    let ledger_dir = TempDir::new().unwrap();
    let ledger = Arc::new(PlanSourceLedger::open(ledger_dir.path()));
    let rig = Rig::new(Some(Arc::clone(&ledger))).await;
    std::fs::write(rig.mother_dir.join("fail"), "").unwrap();
    let plan = rig.plan("p.md");

    let res = rig.enqueue(&plan).await;

    assert!(res.get("error").is_some(), "mother add failed: {res}");
    assert!(rig.queued_ids().is_empty());
    let file = ledger_dir.path().join("job-plan-sources.jsonl");
    let recorded = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(recorded.trim().is_empty(), "ledger holds {recorded:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-6  PrRef
// ═════════════════════════════════════════════════════════════════════════════

fn parsed(s: &str) -> Option<(String, String, u64)> {
    PrRef::parse(s).map(|r| (r.owner, r.repo, r.number))
}

fn triple(o: &str, r: &str, n: u64) -> Option<(String, String, u64)> {
    Some((o.to_owned(), r.to_owned(), n))
}

#[test]
fn a_github_pull_url_parses_to_owner_repo_and_number() {
    assert_eq!(parsed("https://github.com/o/r/pull/7"), triple("o", "r", 7));
    assert_eq!(
        parsed("https://github.com/my-org/my.repo_x/pull/1234"),
        triple("my-org", "my.repo_x", 1234)
    );
}

#[test]
fn a_pull_url_with_a_trailing_path_fragment_or_query_still_parses() {
    for url in [
        "https://github.com/o/r/pull/7/",
        "https://github.com/o/r/pull/7/files",
        "https://github.com/o/r/pull/7/commits/abc123",
        "https://github.com/o/r/pull/7#issuecomment-99",
        "https://github.com/o/r/pull/7?notification_referrer_id=x",
        "https://github.com/o/r/pull/7/files?w=1#diff-abc",
    ] {
        assert_eq!(parsed(url), triple("o", "r", 7), "{url}");
    }
}

#[test]
fn the_short_owner_repo_hash_number_form_parses() {
    assert_eq!(parsed("o/r#7"), triple("o", "r", 7));
    assert_eq!(
        parsed("carefeed/portal#1042"),
        triple("carefeed", "portal", 1042)
    );
}

#[test]
fn every_spelling_of_a_pr_has_the_same_canonical_url() {
    for s in [
        "https://github.com/o/r/pull/7",
        "https://github.com/o/r/pull/7/files#diff-1",
        "o/r#7",
    ] {
        assert_eq!(
            PrRef::parse(s).unwrap().url(),
            "https://github.com/o/r/pull/7",
            "{s}"
        );
    }
}

#[test]
fn text_that_is_not_a_github_pr_reference_does_not_parse() {
    for s in [
        "",
        "not a pr",
        "o/r",
        "o/r#",
        "o/r#abc",
        "#7",
        "https://github.com/o/r",
        "https://github.com/o/r/pull/",
        "https://github.com/o/r/pull/abc",
        "https://github.com/o/r/issues/7",
        "https://gitlab.com/o/r/pull/7",
        "https://github.com/o/pull/7",
    ] {
        assert_eq!(parsed(s), None, "{s:?} is not a PR reference");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-7  the PR-state query
// ═════════════════════════════════════════════════════════════════════════════

fn targets(n: usize) -> Vec<Target> {
    (1..=n)
        .map(|i| Target {
            repo: "o/r".to_owned(),
            number: i as u64,
        })
        .collect()
}

fn words(q: &str) -> BTreeSet<&str> {
    q.split(|c: char| !c.is_ascii_alphanumeric()).collect()
}

#[test]
fn the_pr_state_query_is_the_lambert_operation_asking_for_state_fields_only() {
    let q = pr_state_query(&targets(1));

    assert!(q.contains("LambertPrState"), "{q}");
    let w = words(&q);
    for field in [
        "number",
        "title",
        "state",
        "merged",
        "mergedAt",
        "updatedAt",
        "url",
    ] {
        assert!(w.contains(field), "the query does not ask for {field}: {q}");
    }
    assert!(q.contains("p0"), "{q}");
    assert!(
        !q.to_lowercase().contains("body"),
        "a PR's text is never asked for: {q}"
    );
    for private in ["comments", "reviews", "commits", "files", "diff"] {
        assert!(!w.contains(private), "the query names {private}: {q}");
    }
}

#[test]
fn the_pr_state_query_also_asks_where_a_pr_was_merged_to() {
    let q = pr_state_query(&targets(1));
    let squeezed: String = q.split_whitespace().collect();

    assert!(words(&q).contains("baseRefName"), "{q}");
    assert!(squeezed.contains("mergeCommit{oid}"), "{q}");
    assert!(
        squeezed.contains("repository{defaultBranchRef{name}}"),
        "{q}"
    );
}

#[test]
fn the_pr_state_query_names_at_most_twenty_prs() {
    let twenty = pr_state_query(&targets(20));
    assert!(twenty.contains("p19"), "{twenty}");
    assert!(!twenty.contains("p20"), "{twenty}");

    let many = pr_state_query(&targets(25));
    assert!(many.contains("p19"), "{many}");
    assert!(!many.contains("p20"), "at most 20 aliases: {many}");
    assert!(!many.contains("p24"), "at most 20 aliases: {many}");
}

// ═════════════════════════════════════════════════════════════════════════════
// L2-8 / L2-9  PrStateCache::refresh against a fake GitHub
// ═════════════════════════════════════════════════════════════════════════════

/// What the fake GitHub says about PR number `n` of any repo: 9000 and up do not
/// exist (`pullRequest: null`); otherwise it is merged, open or closed by
/// `n % 3` (0, 1, 2).
fn truth(n: u64) -> &'static str {
    if n >= 9000 {
        "MISSING"
    } else {
        match n % 3 {
            0 => "MERGED",
            1 => "OPEN",
            _ => "CLOSED",
        }
    }
}

fn url_of(n: u64) -> String {
    format!("https://github.com/o/r/pull/{n}")
}

fn urls(range: std::ops::RangeInclusive<u64>) -> Vec<String> {
    range.map(url_of).collect()
}

/// The aliases a query asks about: `(alias, owner, name, number)`.
fn aliases_in(query: &str) -> Vec<(String, String, String, u64)> {
    let re = regex::Regex::new(
        r#"(p\d+)\s*:\s*repository\(\s*owner:\s*"([^"]+)"\s*,\s*name:\s*"([^"]+)"\s*\)\s*\{\s*pullRequest\(\s*number:\s*(\d+)\s*\)"#,
    )
    .unwrap();
    re.captures_iter(query)
        .map(|c| {
            (
                c[1].to_owned(),
                c[2].to_owned(),
                c[3].to_owned(),
                c[4].parse().unwrap(),
            )
        })
        .collect()
}

fn query_of(req: &Request) -> String {
    let body: Value = req.body_json().expect("a JSON request body");
    body["query"].as_str().expect("a query").to_owned()
}

/// GitHub answering every PR-state query from [`truth`].
fn answer_from_truth(req: &Request) -> ResponseTemplate {
    let mut data = serde_json::Map::new();
    data.insert(
        "rateLimit".into(),
        json!({"cost":1,"remaining":4990,"limit":5000,"resetAt":"2026-12-22T20:00:00Z"}),
    );
    for (alias, owner, name, n) in aliases_in(&query_of(req)) {
        let pr = match truth(n) {
            "MISSING" => Value::Null,
            state => json!({
                "number": n,
                "title": format!("title {n}"),
                "state": state,
                "merged": state == "MERGED",
                "mergedAt": if state == "MERGED" { json!("2026-12-01T00:00:00Z") } else { Value::Null },
                "updatedAt": "2026-12-02T00:00:00Z",
                "url": format!("https://github.com/{owner}/{name}/pull/{n}"),
                "baseRefName": "main",
                "mergeCommit": if state == "MERGED" { json!({"oid": oid_of(n)}) } else { Value::Null },
                "repository": {"defaultBranchRef": {"name": "main"}},
            }),
        };
        data.insert(alias, json!({ "pullRequest": pr }));
    }
    ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
}

fn rate_limited() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "errors": [{"type": "RATE_LIMITED", "message": "API rate limit exceeded"}],
        "data": null
    }))
}

async fn github_answering_from_truth() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(answer_from_truth)
        .mount(&server)
        .await;
    server
}

fn api(server: &MockServer) -> Api {
    Api::new(reqwest::Client::new(), "ghp_test".into(), server.uri())
}

async fn graphql_requests(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
}

fn status_word(s: &PrState) -> Value {
    serde_json::to_value(s.status).unwrap()
}

fn have_state(cache: &PrStateCache, all: &[String]) -> usize {
    all.iter().filter(|u| cache.get(u).is_some()).count()
}

#[tokio::test]
async fn refresh_fetches_merged_open_and_closed_prs_with_their_titles_and_merge_times() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=6); // 1 open, 2 closed, 3 merged, 4 open, 5 closed, 6 merged

    let report = cache.refresh(&api(&server), &all, 100).await;

    assert_eq!(report.fetched, 6);
    assert!(!report.rate_limited);
    for (n, want) in [(1, "open"), (2, "closed"), (3, "merged"), (6, "merged")] {
        let st = cache.get(&url_of(n)).unwrap_or_else(|| panic!("PR {n}"));
        assert_eq!(status_word(&st), json!(want), "PR {n}");
        assert_eq!(st.number, n);
        assert_eq!(st.title, format!("title {n}"));
        assert_eq!(st.url, url_of(n));
        assert_eq!(st.merged_at.is_some(), want == "merged", "PR {n}");
        assert!(st.updated_at.is_some(), "PR {n}");
    }
    assert!(cache.get("https://github.com/o/r/pull/999").is_none());
}

#[tokio::test]
async fn refresh_sends_at_most_twenty_prs_per_request() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=45);

    let report = cache.refresh(&api(&server), &all, 1000).await;

    let reqs = graphql_requests(&server).await;
    let mut sizes: Vec<usize> = reqs
        .iter()
        .map(|r| aliases_in(&query_of(r)).len())
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![5, 20, 20], "45 PRs go in three requests");
    assert_eq!(report.fetched, 45);
    assert!(!report.rate_limited);
    assert_eq!(have_state(&cache, &all), 45);
    // Every PR asked about once, and only the Lambert operation, no PR text.
    let asked: BTreeSet<u64> = reqs
        .iter()
        .flat_map(|r| aliases_in(&query_of(r)))
        .map(|(_, _, _, n)| n)
        .collect();
    assert_eq!(asked, (1..=45).collect::<BTreeSet<u64>>());
    for r in &reqs {
        let q = query_of(r);
        assert!(q.contains("LambertPrState"), "{q}");
        assert!(!q.to_lowercase().contains("body"), "{q}");
    }
}

#[tokio::test]
async fn refresh_spends_no_more_than_its_budget_of_prs() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=45);

    let report = cache.refresh(&api(&server), &all, 20).await;

    assert_eq!(report.fetched, 20);
    assert_eq!(have_state(&cache, &all), 20);
    let reqs = graphql_requests(&server).await;
    let asked: usize = reqs.iter().map(|r| aliases_in(&query_of(r)).len()).sum();
    assert_eq!(asked, 20, "no PR beyond the budget is asked about");
}

#[tokio::test]
async fn refresh_with_a_budget_of_zero_asks_github_nothing() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=5);

    let report = cache.refresh(&api(&server), &all, 0).await;

    assert_eq!(report.fetched, 0);
    assert!(!report.rate_limited);
    assert!(graphql_requests(&server).await.is_empty());
    assert_eq!(have_state(&cache, &all), 0);
}

#[tokio::test]
async fn a_pr_github_answers_null_for_is_recorded_as_unknown() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let missing = url_of(9001);
    let all = vec![url_of(1), missing.clone()];

    cache.refresh(&api(&server), &all, 10).await;

    let st = cache.get(&missing).expect("an answer was recorded");
    assert_eq!(status_word(&st), json!("unknown"));
    assert_eq!(st.merged_at, None);
    assert_eq!(status_word(&cache.get(&url_of(1)).unwrap()), json!("open"));
}

#[tokio::test]
async fn refreshed_states_are_on_disk_for_the_next_cache() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let all = urls(1..=45);
    let first = PrStateCache::open(dir.path());
    first.refresh(&api(&server), &all, 1000).await;

    assert!(
        dir.path().join("pr-states.json").is_file(),
        "the cache is kept in pr-states.json"
    );
    let second = PrStateCache::open(dir.path());
    assert_eq!(have_state(&second, &all), 45);
    for n in [1_u64, 2, 3, 44, 45] {
        let (a, b) = (
            first.get(&url_of(n)).unwrap(),
            second.get(&url_of(n)).unwrap(),
        );
        assert_eq!(status_word(&a), status_word(&b), "PR {n}");
        assert_eq!(a.title, b.title);
        assert_eq!(a.merged_at, b.merged_at);
        assert_eq!(a.fetched_at, b.fetched_at);
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[tokio::test]
async fn stale_is_what_was_never_fetched_plus_open_and_unknown_prs_older_than_ten_minutes() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let (open, closed, merged, unknown) = (url_of(1), url_of(2), url_of(3), url_of(9001));
    let known = vec![
        open.clone(),
        closed.clone(),
        merged.clone(),
        unknown.clone(),
    ];
    let never = url_of(77);

    // Nothing fetched yet: everything is stale.
    let now = Utc::now();
    let mut ask = known.clone();
    ask.push(never.clone());
    assert_eq!(sorted(cache.stale(&ask, now)), sorted(ask.clone()));

    cache.refresh(&api(&server), &known, 10).await;
    let fetched_at: DateTime<Utc> = cache.get(&open).unwrap().fetched_at;
    let minutes = |m: i64| fetched_at + chrono::Duration::minutes(m);

    // Fresh: only what was never fetched.
    assert_eq!(cache.stale(&ask, minutes(9)), vec![never.clone()]);

    // Past ten minutes: open and unknown are stale, merged and closed are not.
    assert_eq!(
        sorted(cache.stale(&ask, minutes(11))),
        sorted(vec![open.clone(), unknown.clone(), never.clone()])
    );

    // A merged or closed PR never changes again, however old.
    let much_later = fetched_at + chrono::Duration::days(400);
    assert_eq!(
        sorted(cache.stale(&known, much_later)),
        sorted(vec![open, unknown])
    );
}

#[tokio::test]
async fn staleness_survives_a_reopen() {
    let server = github_answering_from_truth().await;
    let dir = TempDir::new().unwrap();
    let all = vec![url_of(1), url_of(3)]; // open, merged
    PrStateCache::open(dir.path())
        .refresh(&api(&server), &all, 10)
        .await;

    let reopened = PrStateCache::open(dir.path());
    let fetched_at = reopened.get(&url_of(1)).unwrap().fetched_at;

    assert!(reopened
        .stale(&all, fetched_at + chrono::Duration::minutes(5))
        .is_empty());
    assert_eq!(
        reopened.stale(&all, fetched_at + chrono::Duration::minutes(15)),
        vec![url_of(1)]
    );
}

#[tokio::test]
async fn a_rate_limit_stops_the_refresh_and_keeps_what_was_already_fetched() {
    let server = MockServer::start().await;
    // The first request is answered; every later one is rate limited.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(answer_from_truth)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(rate_limited())
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=45);

    let report = cache.refresh(&api(&server), &all, 1000).await;

    assert!(report.rate_limited);
    assert_eq!(report.fetched, 20, "the first batch made it");
    assert_eq!(have_state(&cache, &all), 20);
    assert_eq!(
        graphql_requests(&server).await.len(),
        2,
        "no request is sent after the rate limit"
    );

    // What was fetched before the limit is persisted.
    let reopened = PrStateCache::open(dir.path());
    assert_eq!(have_state(&reopened, &all), 20);
}

#[tokio::test]
async fn a_rate_limit_on_the_first_request_fetches_nothing_and_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(rate_limited())
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=5);

    let report = cache.refresh(&api(&server), &all, 100).await;

    assert!(report.rate_limited);
    assert_eq!(report.fetched, 0);
    assert_eq!(have_state(&cache, &all), 0);
    assert_eq!(graphql_requests(&server).await.len(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// Did merged work reach the default branch?
// ═════════════════════════════════════════════════════════════════════════════

/// A branch a stacked pull request is merged into.
const OTHER_BASE: &str = "stack/part-1";

/// The merge commit GitHub reports for PR `n`.
fn oid_of(n: u64) -> String {
    format!("{n:040x}")
}

/// PR `n` as GraphQL answers it once merged into `base`, in a repository whose
/// default branch is `main`.
fn merged_into(n: u64, base: &str) -> Value {
    json!({
        "number": n,
        "title": format!("title {n}"),
        "state": "MERGED",
        "merged": true,
        "mergedAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-02T00:00:00Z",
        "url": url_of(n),
        "baseRefName": base,
        "mergeCommit": {"oid": oid_of(n)},
        "repository": {"defaultBranchRef": {"name": "main"}},
    })
}

/// REST `compare`'s answer, reduced to what matters.
fn compare_says(status: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "status": status, "ahead_by": 0, "behind_by": 0, "total_commits": 0, "commits": [],
    }))
}

/// GitHub: GraphQL answers each PR asked about from `prs` (by number; `null`
/// when not there), and a compare is answered by the merge commit it names.
async fn github_with_prs(prs: Vec<Value>, compares: Vec<(u64, ResponseTemplate)>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(move |req: &Request| {
            let mut data = serde_json::Map::new();
            for (alias, _, _, n) in aliases_in(&query_of(req)) {
                let pr = prs
                    .iter()
                    .find(|p| p["number"] == n)
                    .cloned()
                    .unwrap_or(Value::Null);
                data.insert(alias, json!({ "pullRequest": pr }));
            }
            ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(move |req: &Request| {
            compares
                .iter()
                .find(|(n, _)| req.url.path().ends_with(&format!("...{}", oid_of(*n))))
                .map_or_else(|| ResponseTemplate::new(404), |(_, answer)| answer.clone())
        })
        .mount(&server)
        .await;
    server
}

/// The paths of the compare requests GitHub saw, sorted.
async fn compares_seen(server: &MockServer) -> Vec<String> {
    let mut paths: Vec<String> = graphql_requests(server)
        .await
        .iter()
        .filter(|r| r.method.as_str() == "GET")
        .map(|r| r.url.path().to_owned())
        .collect();
    paths.sort();
    paths
}

fn landed_of(cache: &PrStateCache, n: u64) -> Option<Landed> {
    cache.get(&url_of(n)).and_then(|s| s.landed)
}

fn merged_elsewhere() -> Option<Landed> {
    Some(Landed::No {
        branch: Some(OTHER_BASE.to_owned()),
    })
}

#[tokio::test]
async fn a_pr_merged_into_the_default_branch_is_on_it_without_any_compare() {
    let server = github_with_prs(vec![merged_into(1, "main")], vec![]).await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());

    cache.refresh(&api(&server), &urls(1..=1), 10).await;

    assert_eq!(landed_of(&cache, 1), Some(Landed::Yes));
    assert!(compares_seen(&server).await.is_empty());
}

#[tokio::test]
async fn a_pr_merged_elsewhere_is_on_the_default_branch_only_if_its_merge_commit_got_there() {
    let server = github_with_prs(
        (1..=4).map(|n| merged_into(n, OTHER_BASE)).collect(),
        vec![
            (1, compare_says("identical")),
            (2, compare_says("behind")),
            (3, compare_says("ahead")),
            (4, compare_says("diverged")),
        ],
    )
    .await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());

    cache.refresh(&api(&server), &urls(1..=4), 10).await;

    assert_eq!(landed_of(&cache, 1), Some(Landed::Yes), "identical");
    assert_eq!(landed_of(&cache, 2), Some(Landed::Yes), "behind");
    assert_eq!(landed_of(&cache, 3), merged_elsewhere(), "ahead");
    assert_eq!(landed_of(&cache, 4), merged_elsewhere(), "diverged");
    let want: Vec<String> = (1..=4)
        .map(|n| format!("/repos/o/r/compare/main...{}", oid_of(n)))
        .collect();
    assert_eq!(compares_seen(&server).await, want);

    // What was learned is there for the next daemon.
    let reopened = PrStateCache::open(dir.path());
    assert_eq!(landed_of(&reopened, 3), merged_elsewhere());
}

#[tokio::test]
async fn when_github_cannot_tell_the_pr_is_unknown_and_the_rest_of_the_batch_keeps_its_answers() {
    let mut prs: Vec<Value> = (1..=10).map(|n| merged_into(n, OTHER_BASE)).collect();
    prs[0] = merged_into(1, "main");
    prs[1]["mergeCommit"] = Value::Null;
    prs[2]["repository"]["defaultBranchRef"] = Value::Null;
    prs[3]["mergeCommit"] = json!({"oid": "abc1234"});
    prs[4]["mergeCommit"] = json!({"oid": "z".repeat(40)});
    prs[8] = json!({
        "number": 9, "title": "title 9", "state": "OPEN", "merged": false,
        "mergedAt": null, "updatedAt": "2026-12-02T00:00:00Z", "url": url_of(9),
        "baseRefName": "main", "mergeCommit": null,
        "repository": {"defaultBranchRef": {"name": "main"}},
    });
    // A SHA-256 repository's commit names are 64 characters long.
    let long_oid = "a".repeat(64);
    prs[9]["mergeCommit"] = json!({ "oid": long_oid });
    let server = github_with_prs(
        prs,
        vec![
            (6, compare_says("sideways")),
            (
                7,
                ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
            ),
            (8, ResponseTemplate::new(500)),
        ],
    )
    .await;
    // PR 10's commit is not one `oid_of` names: answer it on its own.
    Mock::given(method("GET"))
        .and(path(format!("/repos/o/r/compare/main...{long_oid}")))
        .respond_with(compare_says("behind"))
        .with_priority(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());

    let report = cache.refresh(&api(&server), &urls(1..=10), 100).await;

    assert_eq!(report.fetched, 10);
    assert!(!report.rate_limited);
    for (n, what) in [
        (2, "no merge commit"),
        (3, "no default branch"),
        (4, "a short commit name"),
        (5, "a commit name that is not hex"),
        (6, "a compare answer nobody knows"),
        (7, "compare 404"),
        (8, "compare 500"),
    ] {
        match landed_of(&cache, n) {
            Some(Landed::Unknown { why }) => {
                assert!(!why.is_empty() && why.len() <= 80, "{what}: {why:?}");
                for private in ["github.com", "/repos/", OTHER_BASE, "title", "Not Found"] {
                    assert!(!why.contains(private), "{what}: {why:?} quotes {private:?}");
                }
            }
            other => panic!("{what}: expected unknown, got {other:?}"),
        }
        let state = cache.get(&url_of(n)).unwrap();
        assert_eq!(status_word(&state), json!("merged"), "{what}");
    }
    assert_eq!(landed_of(&cache, 1), Some(Landed::Yes));
    assert_eq!(status_word(&cache.get(&url_of(9)).unwrap()), json!("open"));
    assert_eq!(landed_of(&cache, 10), Some(Landed::Yes));
    let mut want: Vec<String> = [oid_of(6), oid_of(7), oid_of(8), long_oid]
        .iter()
        .map(|oid| format!("/repos/o/r/compare/main...{oid}"))
        .collect();
    want.sort();
    assert_eq!(
        compares_seen(&server).await,
        want,
        "nothing is compared that cannot be"
    );
}

#[tokio::test]
async fn a_rate_limited_compare_ends_the_run_keeping_what_was_already_fetched() {
    // PR 22, in the second batch of twenty, is the one that has to be compared.
    let mut prs: Vec<Value> = (1..=45).map(|n| merged_into(n, "main")).collect();
    prs[21] = merged_into(22, OTHER_BASE);
    let server = github_with_prs(
        prs,
        vec![(
            22,
            ResponseTemplate::new(429).insert_header("retry-after", "60"),
        )],
    )
    .await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());

    let report = cache.refresh(&api(&server), &urls(1..=45), 1000).await;

    assert!(report.rate_limited);
    let posts = graphql_requests(&server)
        .await
        .iter()
        .filter(|r| r.method.as_str() == "POST")
        .count();
    assert_eq!(posts, 2, "no batch is asked for after the limit");
    let reopened = PrStateCache::open(dir.path());
    for n in 1..=20 {
        assert_eq!(landed_of(&reopened, n), Some(Landed::Yes), "PR {n}");
    }
    let later = Utc::now() + chrono::Duration::minutes(11);
    assert_eq!(
        reopened.stale(&[url_of(22)], later),
        vec![url_of(22)],
        "the PR that was not answered is asked about again"
    );
    assert!(
        !matches!(
            landed_of(&reopened, 22),
            Some(Landed::Yes | Landed::No { .. })
        ),
        "a limit is no answer"
    );
}

#[tokio::test]
async fn the_default_branchs_name_is_percent_encoded_in_the_compare_path() {
    let mut pr = merged_into(1, OTHER_BASE);
    pr["repository"]["defaultBranchRef"]["name"] = json!("trunk/#1%");
    let server = github_with_prs(vec![pr], vec![(1, compare_says("behind"))]).await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());

    cache.refresh(&api(&server), &urls(1..=1), 10).await;

    let seen = compares_seen(&server).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(
        seen[0].to_uppercase(),
        format!("/repos/o/r/compare/trunk%2F%231%25...{}", oid_of(1)).to_uppercase()
    );
    assert_eq!(landed_of(&cache, 1), Some(Landed::Yes));
}

// ── how long an answer keeps ──────────────────────────────────────────────

/// One `pr-states.json` entry as a daemon wrote it at `fetched`; `landed` is
/// left out entirely when `None`, as an older daemon wrote it.
fn stored(n: u64, status: &str, landed: Option<Value>, fetched: &str) -> (String, Value) {
    let mut entry = json!({
        "url": url_of(n), "number": n, "repo": "o/r", "title": format!("title {n}"),
        "status": status, "merged_at": null, "updated_at": null, "fetched_at": fetched,
    });
    if let Some(landed) = landed {
        entry["landed"] = landed;
    }
    (url_of(n), entry)
}

fn cache_holding(dir: &Path, entries: Vec<(String, Value)>) -> PrStateCache {
    let map: serde_json::Map<String, Value> = entries.into_iter().collect();
    std::fs::write(dir.join("pr-states.json"), Value::Object(map).to_string()).unwrap();
    PrStateCache::open(dir)
}

#[test]
fn a_merged_pr_is_asked_about_again_until_it_is_known_to_be_on_the_default_branch() {
    let at = "2026-12-03T00:00:00Z";
    let dir = TempDir::new().unwrap();
    let cache = cache_holding(
        dir.path(),
        vec![
            stored(1, "closed", None, at),
            stored(2, "merged", Some(json!("yes")), at),
            stored(3, "merged", Some(json!({"no": {"branch": OTHER_BASE}})), at),
            stored(
                4,
                "merged",
                Some(json!({"unknown": {"why": "no answer"}})),
                at,
            ),
            stored(5, "merged", None, at),
        ],
    );
    let all = urls(1..=5);
    let fetched: DateTime<Utc> = at.parse().unwrap();
    let stale_after = |m: i64| sorted(cache.stale(&all, fetched + chrono::Duration::minutes(m)));

    assert_eq!(
        cache.get(&url_of(5)).expect("an old file loads").landed,
        None
    );
    assert_eq!(stale_after(0), vec![url_of(5)], "never checked: at once");
    assert_eq!(stale_after(9), vec![url_of(5)]);
    assert_eq!(
        stale_after(11),
        vec![url_of(4), url_of(5)],
        "unknown: 10 min"
    );
    assert_eq!(stale_after(59), vec![url_of(4), url_of(5)]);
    assert_eq!(
        stale_after(61),
        vec![url_of(3), url_of(4), url_of(5)],
        "merged elsewhere: an hour"
    );
    assert_eq!(
        stale_after(60 * 24 * 400),
        vec![url_of(3), url_of(4), url_of(5)],
        "closed, and merged onto the default branch: never"
    );
}

#[tokio::test]
async fn a_merged_pr_github_no_longer_answers_for_stays_merged() {
    let server = github_with_prs(vec![], vec![]).await;
    let dir = TempDir::new().unwrap();
    let cache = cache_holding(
        dir.path(),
        vec![stored(1, "merged", None, "2020-01-01T00:00:00Z")],
    );

    cache.refresh(&api(&server), &urls(1..=1), 10).await;

    let state = cache.get(&url_of(1)).unwrap();
    assert_eq!(status_word(&state), json!("merged"));
    assert!(
        matches!(state.landed, Some(Landed::Unknown { .. })),
        "{state:?}"
    );
}

#[tokio::test]
async fn a_yes_is_not_overwritten_by_a_slower_refresh_that_got_no_answer() {
    // Two refreshes overlap: the first to start is answered last, with nothing.
    let slow = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(600))
                .set_body_json(json!({"data": {"p0": {"pullRequest": null}}})),
        )
        .mount(&slow)
        .await;
    let fast = github_with_prs(vec![merged_into(1, "main")], vec![]).await;
    let dir = TempDir::new().unwrap();
    let cache = PrStateCache::open(dir.path());
    let all = urls(1..=1);
    let (slow_api, fast_api) = (api(&slow), api(&fast));

    tokio::join!(cache.refresh(&slow_api, &all, 10), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cache.refresh(&fast_api, &all, 10).await
    });

    assert_eq!(graphql_requests(&slow).await.len(), 1, "both were asked");
    for cache in [&cache, &PrStateCache::open(dir.path())] {
        assert_eq!(landed_of(cache, 1), Some(Landed::Yes));
        assert_eq!(
            status_word(&cache.get(&url_of(1)).unwrap()),
            json!("merged")
        );
    }
}

/// PR `n` as GraphQL answers it when not merged: `state` is OPEN or CLOSED.
fn not_merged(n: u64, state: &str) -> Value {
    let mut pr = merged_into(n, "main");
    pr["state"] = json!(state);
    pr["merged"] = json!(false);
    pr["mergedAt"] = Value::Null;
    pr["mergeCommit"] = Value::Null;
    pr
}

#[tokio::test]
async fn a_stored_merged_pr_stays_merged_when_github_says_open_or_closed() {
    let old = "2020-01-01T00:00:00Z";
    // Every kind of merged entry that is still asked about.
    let answers_still_open = [
        None,
        Some(json!({"no": {"branch": OTHER_BASE}})),
        Some(json!({"unknown": {"why": "no answer"}})),
    ];
    for state in ["OPEN", "CLOSED"] {
        let server = github_with_prs((1..=3).map(|n| not_merged(n, state)).collect(), vec![]).await;
        let dir = TempDir::new().unwrap();
        let cache = cache_holding(
            dir.path(),
            (1..)
                .zip(&answers_still_open)
                .map(|(n, landed)| stored(n, "merged", landed.clone(), old))
                .collect(),
        );

        cache.refresh(&api(&server), &urls(1..=3), 10).await;

        assert_eq!(graphql_requests(&server).await.len(), 1, "they were asked");
        for cache in [&cache, &PrStateCache::open(dir.path())] {
            for n in 1..=3 {
                assert_eq!(
                    status_word(&cache.get(&url_of(n)).unwrap()),
                    json!("merged"),
                    "PR {n} after GitHub said {state}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_yes_is_not_overwritten_by_a_slower_refresh_that_saw_the_pr_open_or_closed() {
    for state in ["OPEN", "CLOSED"] {
        let slow = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(600))
                    .set_body_json(json!({"data": {"p0": {"pullRequest": not_merged(1, state)}}})),
            )
            .mount(&slow)
            .await;
        let fast = github_with_prs(vec![merged_into(1, "main")], vec![]).await;
        let dir = TempDir::new().unwrap();
        let cache = PrStateCache::open(dir.path());
        let all = urls(1..=1);
        let (slow_api, fast_api) = (api(&slow), api(&fast));

        tokio::join!(cache.refresh(&slow_api, &all, 10), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cache.refresh(&fast_api, &all, 10).await
        });

        assert_eq!(graphql_requests(&slow).await.len(), 1, "both were asked");
        for cache in [&cache, &PrStateCache::open(dir.path())] {
            assert_eq!(landed_of(cache, 1), Some(Landed::Yes), "{state}");
            assert_eq!(
                status_word(&cache.get(&url_of(1)).unwrap()),
                json!("merged"),
                "{state}"
            );
        }
    }
}

// ── a file that cannot be read ────────────────────────────────────────────

#[test]
fn every_damaged_pr_cache_is_kept_aside_and_none_replaces_an_earlier_one() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("pr-states.json");
    let damaged: [&[u8]; 2] = [b"{\"first\": ", b"not json, the second time"];

    for bytes in damaged {
        std::fs::write(&file, bytes).unwrap();
        PrStateCache::open(dir.path());
    }

    let kept: Vec<Vec<u8>> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name() != "pr-states.json" && e.file_type().unwrap().is_file())
        .map(|e| std::fs::read(e.path()).unwrap())
        .collect();
    for bytes in damaged {
        assert!(
            kept.iter().any(|k| k == bytes),
            "{:?} is gone",
            String::from_utf8_lossy(bytes)
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A job plan Mother accepts, and the job it queues linked back to its task
// ═════════════════════════════════════════════════════════════════════════════

/// Mother's rules for a plan's `suggested_config` (`mother add` refuses a plan
/// that breaks them).
fn assert_mother_accepts(plan: &str) {
    let block = plan
        .split("```yaml\n")
        .skip(1)
        .filter_map(|rest| rest.split_once("```").map(|(block, _)| block))
        .find(|block| block.contains("suggested_config"))
        .unwrap_or_else(|| panic!("no suggested_config block:\n{plan}"));
    let parsed: serde_yaml::Value = serde_yaml::from_str(block).expect("the block is YAML");
    for agent in ["cody", "redd", "marty", "perri"] {
        let entry = &parsed["suggested_config"][agent];
        let rationale = entry["rationale"].as_str().unwrap_or_default();
        assert!(
            !rationale.trim().is_empty() && rationale.chars().count() <= 200,
            "{agent} needs a rationale of at most 200 characters:\n{block}"
        );
        if entry["skip"].as_bool() == Some(true) {
            continue;
        }
        let model = entry["model"].as_str().unwrap_or_default();
        let effort = entry["effort"].as_str().unwrap_or_default();
        assert!(
            ["haiku", "sonnet", "opus"].contains(&model),
            "{agent}: model {model:?}\n{block}"
        );
        assert!(
            ["low", "medium", "high", "xhigh", "max"].contains(&effort),
            "{agent}: effort {effort:?}\n{block}"
        );
        if model == "haiku" || (model == "sonnet" && effort == "low") {
            assert!(
                rationale.starts_with("downgrade:"),
                "{agent}: a downgrade says so\n{block}"
            );
        }
    }
}

/// The host fixture's plan tree, with `dot-claude` given its real name.
fn copy_plan_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = if name == "dot-claude" {
            ".claude".into()
        } else {
            name
        };
        if entry.file_type().unwrap().is_dir() {
            copy_plan_tree(&entry.path(), &to.join(name));
        } else {
            std::fs::copy(entry.path(), to.join(name)).unwrap();
        }
    }
}

async fn lambert_call(state: &McpSharedState, name: &str, args: Value) -> Value {
    match dispatch(name, Some(&args), state, Some("cody-lambert")).await {
        ToolResult::Ok(content) => {
            serde_json::from_str(content[0]["text"].as_str().expect("text")).expect("JSON")
        }
        ToolResult::UnknownTool(n) => panic!("{name}: UnknownTool({n})"),
        _ => panic!("{name}: refused"),
    }
}

#[tokio::test]
async fn the_job_plan_written_for_a_ready_task_is_one_mother_takes_and_the_job_links_back() {
    let ledger_dir = TempDir::new().unwrap();
    let ledger = Arc::new(PlanSourceLedger::open(ledger_dir.path()));
    let rig = Rig::new(Some(Arc::clone(&ledger))).await;

    let tree = TempDir::new().unwrap();
    copy_plan_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lambert/host"),
        tree.path(),
    );
    let root = tree.path().join("root");
    let mother_home = tree.path().join("mother");
    std::fs::create_dir_all(mother_home.join("jobs")).unwrap();
    std::fs::create_dir_all(mother_home.join("events")).unwrap();
    // The settings a daemon with nothing configured but the root would use.
    let config = Config {
        lambert: LambertConfig {
            root: Some(root.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    let engine = Engine::open(EngineConfig {
        root: root.clone(),
        state_dir: tree.path().join("state"),
        clock: Arc::new(FixedClock("2026-12-23T03:00:00Z".parse().unwrap())),
        settings: config.lambert_settings(),
    })
    .expect("the engine opens");
    let processes: ProcessTable = [
        (1, 0, "/sbin/launchd"),
        (100, 1, "-zsh"),
        (200, 100, "claude --agent cody"),
        (300, 200, "bash"),
    ]
    .into_iter()
    .map(|(pid, ppid, args): (u32, u32, &str)| (pid, ppid, args.to_owned()))
    .collect();
    let mut state = rig.state.clone();
    state.lambert = Some(Arc::new(LambertHost::new(
        engine,
        Availability::Available,
        JobHistory::new(mother_home.clone()),
        FingerprintCache::default(),
        Some(Arc::clone(&ledger)),
        PrStateCache::open(tree.path().join("prs")),
        None,
        Arc::new(move || Some(processes.clone())),
    )));
    state.caller = OfferCaller {
        conn: 7,
        pid: Some(300),
    };

    let created = lambert_call(
        &state,
        "lambert.node_create",
        json!({
            "parent_id": "demo",
            "node_id": "demo.task-c",
            "title": "Task C",
            "grain": "task",
            "body": "Do the C work.",
            "approach": {
                "summary": "Do the C work in one pass.",
                "commits_to": ["one pass"],
                "touches": ["src/c.rs"],
            },
            "done_when": "The C work is done.",
        }),
    )
    .await;
    assert!(created.get("error").is_none(), "{created}");

    let written = lambert_call(
        &state,
        "lambert.job_plan",
        json!({"node_id": "demo.task-c"}),
    )
    .await;
    assert!(written.get("error").is_none(), "{written}");
    let plan_path = root.join(written["path"].as_str().expect("a path"));
    let plan = std::fs::read_to_string(&plan_path).expect("the plan is on disk");
    assert_mother_accepts(&plan);
    let print = FingerprintCache::default().of(&plan_path).unwrap();
    assert_eq!(print.node_ids, vec!["demo.task-c"], "{plan}");

    let queued = rig.enqueue(&plan_path).await;
    assert_eq!(queued["id"], "job1", "{queued}");
    // What Mother keeps of a job it took: its record and a copy of the plan.
    std::fs::write(
        mother_home.join("jobs/job1.json"),
        json!({
            "id": "job1", "title": "Task C", "repo": "demo", "state": "queued",
            "created_at": "2026-12-23T02:00:00Z", "plan_path": plan_path,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(mother_home.join("events/job1-plan.md"), &plan).unwrap();

    let got = lambert_call(&state, "lambert.get", json!({"node_id": "demo.task-c"})).await;
    assert!(
        got["mother_jobs"]
            .as_array()
            .is_some_and(|jobs| jobs.iter().any(|j| j["id"] == "job1")),
        "the job is linked to its task: {got}"
    );
    assert_eq!(got["status"], "in-progress", "{got}");
}
