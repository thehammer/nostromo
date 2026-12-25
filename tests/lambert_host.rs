//! Lambert slice NS2: the host guard and the warm path.
//!
//! What a Nostromo daemon does around `lambert-core`: decide whether this host
//! has the plan tree at all (`Availability`), refuse writes from a Mother job's
//! own session (`caller`), and run the real engine over the real adapter so a
//! job Mother already knows about moves its task to `in-progress` on disk
//! (NS2-5, PRD c.15).
//!
//! The static trees are `tests/fixtures/lambert/host/` (a lambert root, `root/`,
//! with a registered PRD `demo` holding two ready tasks, `demo.task-a` and
//! `demo.task-b`, and an unregistered PRD `notes` with no front matter; plus
//! `state/`, an engine state dir whose `derived-status.json` remembers every
//! node as `ready`) and `tests/fixtures/lambert/mother_root/` (Mother's jobs:
//! `job-live-1` is `running` with a plan carrying `Node: demo.task-a`;
//! `job-live-2` is `queued` with no node).
//!
//! Notes on the fixture:
//!
//! - The root's `.claude/` folder is stored as `dot-claude/` (a global
//!   gitignore swallows `.claude/`); the copy helper renames it back.
//! - Lambert's status write-back is edge-triggered: a node's first sight only
//!   records its computed status. The seeded `derived-status.json` stands for
//!   "the daemon already saw this tree as `ready`", so ONE read that now shows
//!   a job is a change and gets written.
//!
//! Nothing here touches `~/.mother`, `~/.nostromo`, the real process table, the
//! network or the process environment.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use lambert_core::clock::FixedClock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use lambert_core::scan::UnregisteredReason;
use lambert_core::schema::Status;
use nostromo::approvals::guard::ProcessTable;
use nostromo::config::DaemonMode;
use nostromo::data::pr_states::PrStateCache;
use nostromo::env_access::broker::ProcessSource;
use nostromo::lambert_host::caller::{is_mother_worker, require_write};
use nostromo::lambert_host::{Availability, LambertHost};
use nostromo::mother::history::JobHistory;
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::MotherJob;
use nostromo::terminal::offers::OfferCaller;
use serde_json::{json, Value};
use tempfile::TempDir;

// ═════════════════════════════════════════════════════════════════════════════
// Rigs and helpers
// ═════════════════════════════════════════════════════════════════════════════

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn mother_root() -> PathBuf {
    manifest_dir().join("tests/fixtures/lambert/mother_root")
}

fn host_fixture() -> PathBuf {
    manifest_dir().join("tests/fixtures/lambert/host")
}

/// Copy `from` into `to`, giving any `dot-claude` folder its real name.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = if name == "dot-claude" {
            ".claude".into()
        } else {
            name
        };
        let dest = to.join(name);
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

fn fixed_clock() -> Arc<FixedClock> {
    Arc::new(FixedClock(
        Utc.with_ymd_and_hms(2026, 12, 23, 3, 0, 0).unwrap(),
    ))
}

fn open_engine(root: &Path, state: &Path) -> Engine {
    Engine::open(EngineConfig {
        root: root.to_path_buf(),
        state_dir: state.to_path_buf(),
        clock: fixed_clock(),
        settings: LambertSettings::default(),
    })
    .expect("the engine opens")
}

fn no_processes() -> ProcessSource {
    Arc::new(|| None)
}

/// A host over a fresh copy of the fixture tree and the fixture Mother root.
struct Rig {
    /// The copy of `tests/fixtures/lambert/host/` (`root/` and `state/`).
    tree: TempDir,
    /// Backs the PR-state cache.
    _prs_dir: TempDir,
    host: LambertHost,
}

impl Rig {
    fn new() -> Rig {
        let tree = TempDir::new().unwrap();
        copy_tree(&host_fixture(), tree.path());
        let prs_dir = TempDir::new().unwrap();
        let engine = open_engine(&tree.path().join("root"), &tree.path().join("state"));
        let host = LambertHost::new(
            engine,
            Availability::Available,
            JobHistory::new(mother_root()),
            FingerprintCache::default(),
            None,
            PrStateCache::open(prs_dir.path()),
            None,
            no_processes(),
        );
        Rig {
            tree,
            _prs_dir: prs_dir,
            host,
        }
    }

    fn root(&self) -> PathBuf {
        self.tree.path().join("root")
    }

    fn task_file(&self, id: &str) -> PathBuf {
        self.root()
            .join(".claude/lambert/nodes/demo")
            .join(format!("{id}.md"))
    }

    fn read_view(&self, live: &[MotherJob]) -> lambert_core::engine::View {
        self.host
            .engine
            .read_view(&self.host.sources(live))
            .expect("a view")
    }
}

fn live_job(id: &str, state: &str) -> MotherJob {
    serde_json::from_value(json!({
        "id": id,
        "state": state,
        "title": "from the live feed",
        "repo": "demo",
    }))
    .expect("a MotherJob")
}

/// The value of the file's front-matter `status:` line.
fn file_status(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix("status: "))
        .unwrap_or_else(|| panic!("no status line in {}", path.display()))
        .trim()
        .to_string()
}

fn table(rows: &[(u32, u32, &str)]) -> ProcessTable {
    rows.iter()
        .map(|(pid, ppid, args)| (*pid, *ppid, (*args).to_owned()))
        .collect()
}

/// launchd -> zsh -> claude -> bash, the shape of a human's own session.
fn interactive() -> ProcessTable {
    table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "-zsh"),
        (200, 100, "claude --agent cody"),
        (300, 200, "bash"),
    ])
}

fn source_of(table: ProcessTable) -> ProcessSource {
    Arc::new(move || Some(table.clone()))
}

fn caller(pid: i32) -> OfferCaller {
    OfferCaller {
        conn: 7,
        pid: Some(pid),
    }
}

fn not_permitted(value: &Value) -> &str {
    let obj = value.as_object().expect("an error object");
    assert_eq!(obj.len(), 2, "exactly error and detail: {value}");
    assert_eq!(obj["error"], "not_permitted", "{value}");
    obj["detail"].as_str().expect("a string detail")
}

const WORKER_DETAIL: &str = "a Mother job's own session may read the plan tree but not write to it";

// ═════════════════════════════════════════════════════════════════════════════
// NS2-1  is_mother_worker
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_process_whose_direct_parent_is_a_mother_job_is_a_worker() {
    let t = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-123"),
        (200, 100, "claude --agent cody"),
    ]);

    assert!(is_mother_worker(&t, 200));
}

#[test]
fn a_process_whose_grandparent_is_a_mother_job_is_a_worker() {
    let t = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "bash /opt/mother/bin/mother-run-job abc"),
        (200, 100, "claude --agent cody"),
        (300, 200, "bash"),
    ]);

    assert!(is_mother_worker(&t, 300));
}

#[test]
fn a_mother_job_deep_in_the_ancestry_still_makes_a_worker() {
    let t = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-9"),
        (200, 100, "node /opt/agent/runner.js"),
        (300, 200, "claude --agent cody"),
        (400, 300, "zsh -c make test"),
        (500, 400, "make test"),
        (600, 500, "cargo test"),
    ]);

    assert!(is_mother_worker(&t, 600));
}

#[test]
fn the_mother_job_process_itself_is_a_worker() {
    let t = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-123"),
    ]);

    assert!(is_mother_worker(&t, 100));
}

#[test]
fn an_interactive_session_is_not_a_worker() {
    assert!(!is_mother_worker(&interactive(), 300));
    assert!(!is_mother_worker(&interactive(), 100));
}

#[test]
fn look_alike_command_names_are_not_mother_jobs() {
    for lookalike in [
        "/Users/x/.mother/bin/mother-run-job-helper job-1",
        "/x/not-mother-run-job job-1",
        "/Users/x/.mother/bin/mother-run-jobs job-1",
        "mother-run-job-helper",
        // Only the basename counts: a directory of that name does not.
        "/x/mother-run-job/other job-1",
    ] {
        let t = table(&[
            (1, 0, "/sbin/launchd"),
            (100, 1, lookalike),
            (200, 100, "claude --agent cody"),
        ]);

        assert!(!is_mother_worker(&t, 200), "{lookalike:?}");
    }
}

#[test]
fn a_mother_job_below_the_caller_does_not_make_the_caller_a_worker() {
    // The caller is the interactive bash; a mother-run-job it spawned later is
    // its child, not its ancestor.
    let mut t = interactive();
    t.push((
        400,
        300,
        "/Users/x/.mother/bin/mother-run-job job-5".to_owned(),
    ));

    assert!(!is_mother_worker(&t, 300));
}

#[test]
fn a_pid_missing_from_the_table_is_not_a_worker() {
    let t = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-1"),
    ]);

    assert!(!is_mother_worker(&t, 9999));
    assert!(!is_mother_worker(&Vec::new(), 100));
}

// ═════════════════════════════════════════════════════════════════════════════
// NS2-2  require_write
// ═════════════════════════════════════════════════════════════════════════════

fn worker_table() -> ProcessTable {
    table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-123"),
        (200, 100, "claude --agent cody"),
        (300, 200, "bash"),
    ])
}

#[test]
fn a_mother_jobs_own_session_may_not_write_the_plan_tree() {
    let err = require_write(&source_of(worker_table()), &caller(300)).unwrap_err();

    assert_eq!(
        err,
        json!({"error": "not_permitted", "detail": WORKER_DETAIL})
    );
}

#[test]
fn an_interactive_session_may_write_the_plan_tree() {
    assert_eq!(
        require_write(&source_of(interactive()), &caller(300)),
        Ok(())
    );
}

#[test]
fn a_caller_with_no_known_pid_may_not_write() {
    let unknown = OfferCaller { conn: 7, pid: None };

    let err = require_write(&source_of(interactive()), &unknown).unwrap_err();

    assert!(not_permitted(&err).contains("caller unknown"), "{err}");
}

#[test]
fn an_in_process_caller_may_not_write() {
    let err = require_write(&source_of(interactive()), &OfferCaller::unknown()).unwrap_err();

    assert!(not_permitted(&err).contains("caller unknown"), "{err}");
}

#[test]
fn a_negative_pid_may_not_write() {
    let err = require_write(&source_of(interactive()), &caller(-1)).unwrap_err();

    assert!(!not_permitted(&err).is_empty());
}

#[test]
fn an_unreadable_process_table_fails_closed() {
    let err = require_write(&no_processes(), &caller(300)).unwrap_err();

    assert!(!not_permitted(&err).is_empty());
}

#[test]
fn a_pid_the_process_table_does_not_list_fails_closed() {
    // The caller exited, or its pid was never real: nothing proves it is not a
    // worker, so it may not write.
    let err = require_write(&source_of(interactive()), &caller(4242)).unwrap_err();

    assert!(!not_permitted(&err).is_empty());
}

#[test]
fn an_ancestry_too_deep_to_walk_fails_closed() {
    // A launcher above the walk's depth limit could not be seen, so a caller
    // that deep may not write (it could be a worker hiding under nested shells).
    let mut rows: Vec<(u32, u32, String)> = vec![(2, 1, "/x/bin/mother-run-job job-1".into())];
    for pid in 3..=20u32 {
        rows.push((pid, pid - 1, "bash".into()));
    }

    let err = require_write(&source_of(rows), &caller(20)).unwrap_err();

    assert!(not_permitted(&err).contains("too deep"), "{err}");
}

#[test]
fn an_ancestry_with_a_missing_parent_fails_closed() {
    // pid 300's parent (250) is not in the table: whatever sits above it
    // cannot be seen, so the caller may not write.
    let rows = table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "-zsh"),
        (300, 250, "bash"),
    ]);

    let err = require_write(&source_of(rows), &caller(300)).unwrap_err();

    assert!(not_permitted(&err).contains("incomplete"), "{err}");
}

#[test]
fn the_process_table_is_read_fresh_for_every_call() {
    let current: Arc<Mutex<Option<ProcessTable>>> = Arc::new(Mutex::new(Some(interactive())));
    let reads = Arc::new(AtomicUsize::new(0));
    let source: ProcessSource = {
        let current = Arc::clone(&current);
        let reads = Arc::clone(&reads);
        Arc::new(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            current.lock().unwrap().clone()
        })
    };
    let who = caller(300);

    assert_eq!(require_write(&source, &who), Ok(()));

    // Same pid, now under a Mother job (a pid reused, or a reparent).
    *current.lock().unwrap() = Some(worker_table());
    assert_eq!(
        require_write(&source, &who).unwrap_err()["detail"],
        WORKER_DETAIL
    );

    // And the table goes unreadable.
    *current.lock().unwrap() = None;
    assert!(require_write(&source, &who).is_err());

    // Back to ordinary.
    *current.lock().unwrap() = Some(interactive());
    assert_eq!(require_write(&source, &who), Ok(()));
    assert_eq!(reads.load(Ordering::SeqCst), 4, "one read per call");
}

// ═════════════════════════════════════════════════════════════════════════════
// NS2-3  Availability
// ═════════════════════════════════════════════════════════════════════════════

fn not_on_this_host(detail: &str) -> Availability {
    Availability::NotOnThisHost {
        detail: detail.to_owned(),
    }
}

#[test]
fn a_primary_with_a_plan_tree_is_available() {
    assert_eq!(
        Availability::resolve(DaemonMode::Primary, "", Path::new("/repos/plans"), true),
        Availability::Available
    );
}

#[test]
fn a_primary_without_a_plan_tree_says_where_it_looked_and_how_to_fix_it() {
    assert_eq!(
        Availability::resolve(DaemonMode::Primary, "", Path::new("/repos/plans"), false),
        not_on_this_host("no docs/prds or .claude/prds under /repos/plans; set [lambert] root")
    );
}

#[test]
fn a_satellite_names_the_host_its_uplink_points_at() {
    assert_eq!(
        Availability::resolve(
            DaemonMode::Satellite,
            "ws://mac-studio.local:47101",
            Path::new("/repos/plans"),
            false,
        ),
        not_on_this_host("the plan tree lives on mac-studio.local")
    );
}

#[test]
fn a_satellite_over_a_secure_uplink_names_the_host_without_scheme_or_port() {
    assert_eq!(
        Availability::resolve(
            DaemonMode::Satellite,
            "wss://studio.example.com:8443",
            Path::new("/repos/plans"),
            false,
        ),
        not_on_this_host("the plan tree lives on studio.example.com")
    );
}

#[test]
fn a_satellite_with_a_local_tree_is_available() {
    assert_eq!(
        Availability::resolve(
            DaemonMode::Satellite,
            "ws://mac-studio.local:47101",
            Path::new("/repos/plans"),
            true,
        ),
        Availability::Available
    );
}

#[test]
fn a_satellite_without_a_local_tree_names_the_uplink_host() {
    assert_eq!(
        Availability::resolve(
            DaemonMode::Satellite,
            "ws://mac-studio.local:47101",
            Path::new("/repos/plans"),
            false,
        ),
        not_on_this_host("the plan tree lives on mac-studio.local")
    );
}

#[test]
fn a_satellite_with_no_usable_uplink_says_the_tree_lives_on_the_primary() {
    for url in ["", "not a url"] {
        assert_eq!(
            Availability::resolve(DaemonMode::Satellite, url, Path::new("/repos/plans"), false),
            not_on_this_host("the plan tree lives on the primary"),
            "uplink url {url:?}"
        );
    }
}

/// An engine over a fresh root that `setup` has populated.
fn engine_over(setup: impl FnOnce(&Path)) -> (TempDir, TempDir, Engine) {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    setup(root.path());
    let engine = open_engine(root.path(), state.path());
    (root, state, engine)
}

fn resolve_primary(engine: &Engine) -> Availability {
    Availability::resolve(DaemonMode::Primary, "", engine.root(), engine.has_tree())
}

#[test]
fn a_root_with_docs_prds_is_available_on_the_primary() {
    let (_r, _s, engine) = engine_over(|root| fs::create_dir_all(root.join("docs/prds")).unwrap());

    assert_eq!(resolve_primary(&engine), Availability::Available);
}

#[test]
fn a_root_with_only_claude_prds_is_available_on_the_primary() {
    let (_r, _s, engine) =
        engine_over(|root| fs::create_dir_all(root.join(".claude/prds")).unwrap());

    assert_eq!(resolve_primary(&engine), Availability::Available);
}

#[test]
fn a_root_with_neither_prd_folder_is_not_on_this_host_and_names_the_root() {
    let (root, _s, engine) = engine_over(|root| fs::create_dir_all(root.join("src")).unwrap());

    let want = not_on_this_host(&format!(
        "no docs/prds or .claude/prds under {}; set [lambert] root",
        engine.root().display()
    ));
    assert_eq!(resolve_primary(&engine), want);
    // The detail names the root the engine was opened on.
    let Availability::NotOnThisHost { detail } = resolve_primary(&engine) else {
        panic!("expected not-on-this-host");
    };
    assert!(
        detail.contains(&root.path().display().to_string()),
        "{detail}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NS2-4  host.check() and host.require_write()
// ═════════════════════════════════════════════════════════════════════════════

fn host_with(availability: Availability, processes: ProcessSource) -> (TempDir, LambertHost) {
    let tmp = TempDir::new().unwrap();
    let prs = tmp.path().join("prs");
    fs::create_dir_all(&prs).unwrap();
    let engine = open_engine(&tmp.path().join("root"), &tmp.path().join("state"));
    let host = LambertHost::new(
        engine,
        availability,
        JobHistory::new(mother_root()),
        FingerprintCache::default(),
        None,
        PrStateCache::open(&prs),
        None,
        processes,
    );
    (tmp, host)
}

#[test]
fn an_available_host_passes_the_check() {
    let (_tmp, host) = host_with(Availability::Available, no_processes());

    assert_eq!(host.check(), Ok(()));
}

#[test]
fn a_host_without_the_tree_refuses_with_not_on_this_host_and_the_reason() {
    let (_tmp, host) = host_with(
        not_on_this_host("the plan tree lives on mac-studio.local"),
        no_processes(),
    );

    assert_eq!(
        host.check(),
        Err(json!({
            "error": "not_on_this_host",
            "detail": "the plan tree lives on mac-studio.local",
        }))
    );
}

#[test]
fn the_host_refuses_a_worker_write_and_allows_an_ordinary_one() {
    let (_a, worker_host) = host_with(Availability::Available, source_of(worker_table()));
    let (_b, plain_host) = host_with(Availability::Available, source_of(interactive()));

    assert_eq!(
        worker_host.require_write(&caller(300)).unwrap_err(),
        json!({"error": "not_permitted", "detail": WORKER_DETAIL})
    );
    assert_eq!(plain_host.require_write(&caller(300)), Ok(()));
}

// ═════════════════════════════════════════════════════════════════════════════
// NS2-5  the real engine over the real adapter (PRD c.15)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_fixture_tree_is_a_valid_tree_with_one_unregistered_prd() {
    let rig = Rig::new();

    let view = rig.read_view(&[]);

    for id in ["demo", "demo.task-a", "demo.task-b"] {
        assert!(view.computed().node(id).is_some(), "{id} is a node");
    }
    // The fixture Mother root's `job-live-1` is running and names demo.task-a.
    assert_eq!(
        view.computed().node("demo.task-a").unwrap().status,
        Status::InProgress
    );
    assert_eq!(
        view.computed().node("demo.task-b").unwrap().status,
        Status::Ready
    );
    let unregistered = view.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert!(unregistered[0].path.ends_with("docs/prds/notes.md"));
    assert_eq!(unregistered[0].reason, UnregisteredReason::NoFrontMatter);
}

#[test]
fn a_job_the_live_feed_has_queued_moves_its_task_to_in_progress_on_disk_in_one_read() {
    // History has job-live-1 as running; the live feed says queued. Either way
    // its plan says `Node: demo.task-a`.
    let rig = Rig::new();
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "ready");

    let view = rig.read_view(&[live_job("job-live-1", "queued")]);

    assert_eq!(
        file_status(&rig.task_file("demo.task-a")),
        "in-progress",
        "the task file on disk"
    );
    assert_eq!(
        view.computed().node("demo.task-a").unwrap().status,
        Status::InProgress
    );
}

#[test]
fn the_same_write_back_happens_when_the_live_feed_is_silent() {
    // No live override: the history record's `running` decides.
    let rig = Rig::new();

    let view = rig.read_view(&[]);

    assert_eq!(file_status(&rig.task_file("demo.task-a")), "in-progress");
    assert_eq!(
        view.computed().node("demo.task-a").unwrap().status,
        Status::InProgress
    );
}

#[test]
fn the_live_feed_wins_over_the_history_record_for_the_same_job() {
    // History says job-live-1 is running (in-progress). The live feed says it
    // failed: the task must follow the live word, not the stale record.
    let rig = Rig::new();

    let view = rig.read_view(&[live_job("job-live-1", "failed")]);

    assert_eq!(
        view.computed().node("demo.task-a").unwrap().status,
        Status::Blocked
    );
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "blocked");
}

#[test]
fn warming_the_host_writes_the_status_back_the_same_way() {
    let rig = Rig::new();
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "ready");

    rig.host.warm(&[live_job("job-live-1", "queued")]);

    assert_eq!(file_status(&rig.task_file("demo.task-a")), "in-progress");
}

#[test]
fn a_task_no_job_names_stays_ready_and_a_job_with_no_node_line_moves_nothing() {
    // job-live-2 is queued but its plan has no `Node:` line; nothing links
    // demo.task-b to any job.
    let rig = Rig::new();

    let view = rig.read_view(&[live_job("job-live-2", "queued")]);

    assert_eq!(file_status(&rig.task_file("demo.task-b")), "ready");
    assert_eq!(
        view.computed().node("demo.task-b").unwrap().status,
        Status::Ready
    );
    // job-live-1 (running in history) still moved its own task.
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "in-progress");
}

#[test]
fn an_unregistered_prd_is_reported_and_never_written() {
    let rig = Rig::new();
    let notes = rig.root().join("docs/prds/notes.md");
    let before = fs::read(&notes).unwrap();

    let view = rig.read_view(&[live_job("job-live-1", "queued")]);

    assert_eq!(fs::read(&notes).unwrap(), before);
    assert!(view
        .unregistered()
        .iter()
        .any(|u| u.path.ends_with("docs/prds/notes.md")));
}

#[test]
fn warming_a_host_whose_engine_cannot_save_its_state_logs_and_does_not_panic() {
    // `derived-status.json` is a directory, so the engine cannot record what it
    // saw: its read fails. `warm` is best-effort and must swallow that.
    let tree = TempDir::new().unwrap();
    copy_tree(&host_fixture(), tree.path());
    let state = tree.path().join("state");
    fs::remove_file(state.join("derived-status.json")).unwrap();
    fs::create_dir(state.join("derived-status.json")).unwrap();
    let prs = TempDir::new().unwrap();
    let engine = open_engine(&tree.path().join("root"), &state);
    let host = LambertHost::new(
        engine,
        Availability::Available,
        JobHistory::new(mother_root()),
        FingerprintCache::default(),
        None,
        PrStateCache::open(prs.path()),
        None,
        no_processes(),
    );
    assert!(
        host.engine.read_view(&host.sources(&[])).is_err(),
        "the setup must make the engine's read fail"
    );

    host.warm(&[]);
    host.warm(&[live_job("job-live-1", "queued")]);
}
