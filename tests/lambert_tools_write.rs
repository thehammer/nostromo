//! Lambert slice NW: the write tools, from the outside.
//!
//! Every call goes through `nostromo::mcp::tools::dispatch`, the way a connected
//! agent reaches it, against a Lambert host over a temp copy of the fixture
//! trees (`tests/fixtures/lambert/host` for the lambert root and engine state,
//! `tests/fixtures/lambert/mother_root` for Mother's jobs; `job-arch-1..4` live
//! only in Mother's ARCHIVE). Nothing here touches `~/.mother`, `~/.nostromo`,
//! the real process table or the real network (GitHub is a wiremock).
//!
//! What is pinned here:
//!
//! * NW-2  `lambert.node_create` makes a child task file at the path
//!   `lambert.get` reports; `lambert.node_update` can declare a task `blocked`
//!   on the operator with a reason; the markdown bodies stay byte-identical
//!   (an update never edits the body; a create writes exactly the body asked for).
//! * NW-3  `lambert.node_link` accepts a job that exists only in Mother's
//!   archive, refuses an unknown one with `job_not_found`, and stores a PR given
//!   as `owner/repo#N` as its full URL.
//! * NW-4  `lambert.resolve` with `reorder` on a file conflict writes both
//!   nodes, and `lambert.conflicts` then shows the conflict resolved.
//! * NW-5  `lambert.backfill` reads PR states that the host has freshly pulled
//!   from GitHub first (propose and apply, not undo); propose writes nothing;
//!   apply writes the front matter; undo restores the exact bytes.
//! * NW-6  A Mother worker's own session may not use any write form of these
//!   tools (`not_permitted`, nothing on disk changes, GitHub is not asked);
//!   reads and `backfill` proposals still answer.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use lambert_core::clock::FixedClock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use nostromo::approvals::guard::ProcessTable;
use nostromo::data::authored_prs::github::Api;
use nostromo::data::pr_states::PrStateCache;
use nostromo::env_access::broker::ProcessSource;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::SessionManager;
use nostromo::lambert_host::{ApiFactory, Availability, LambertHost};
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use nostromo::mother::history::JobHistory;
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::MotherJob;
use nostromo::terminal::offers::OfferCaller;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ═════════════════════════════════════════════════════════════════════════════
// Rig
// ═════════════════════════════════════════════════════════════════════════════

/// The session tag every call comes from.
const PTY: &str = "cody-lambert";

/// The pull request of the archived job `job-arch-1`.
const ARCH_PR_URL: &str = "https://github.com/o/r/pull/101";

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn mother_fixture() -> PathBuf {
    manifest_dir().join("tests/fixtures/lambert/mother_root")
}

fn host_fixture() -> PathBuf {
    manifest_dir().join("tests/fixtures/lambert/host")
}

/// Copy `from` into `to`, giving any `dot-claude` folder its real name (a
/// global gitignore swallows `.claude/`, so the fixture stores it renamed).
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

/// The same shape under a Mother job: pid 300 is a worker's own shell.
fn worker() -> ProcessTable {
    table(&[
        (1, 0, "/sbin/launchd"),
        (100, 1, "/Users/x/.mother/bin/mother-run-job job-123"),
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

/// A GitHub client against the mock server, as the host's factory would build.
fn api_factory(server: &MockServer) -> ApiFactory {
    let uri = server.uri();
    Arc::new(move || {
        Some(Api::new(
            reqwest::Client::new(),
            "ghp_test".into(),
            uri.clone(),
        ))
    })
}

/// One daemon-hosted MCP state with a Lambert host over a temp copy of the
/// fixture tree.
struct World {
    tree: TempDir,
    _prs_dir: TempDir,
    _sessions: TempDir,
    _bcast: broadcast::Receiver<nostromo::ipc::protocol::ServerMsg>,
    _jobs_tx: watch::Sender<Vec<MotherJob>>,
    state: McpSharedState,
}

struct Build {
    processes: ProcessSource,
    api: Option<ApiFactory>,
}

impl Build {
    /// An available host and an ordinary (human) caller at pid 300, without a
    /// GitHub client.
    fn new() -> Build {
        Build {
            processes: source_of(interactive()),
            api: None,
        }
    }

    fn worker(mut self) -> Build {
        self.processes = source_of(worker());
        self
    }

    fn github(mut self, factory: ApiFactory) -> Build {
        self.api = Some(factory);
        self
    }

    fn no_github_token(mut self) -> Build {
        self.api = Some(Arc::new(|| None));
        self
    }

    fn build(self) -> World {
        let tree = TempDir::new().unwrap();
        copy_tree(&host_fixture(), tree.path());
        let root = tree.path().join("root");
        // Mother's jobs: a temp copy where the archived `job-arch-1` carries
        // the state Mother really writes for a job that finished its work,
        // `succeeded` (the fixture says `merged`, which is not a Mother state).
        let mother = tree.path().join("mother");
        copy_tree(&mother_fixture(), &mother);
        let arch_1 = mother.join("archive/2026-11/job-arch-1.json");
        let job = fs::read_to_string(&arch_1).unwrap();
        let job = job.replacen("\"state\":\"merged\"", "\"state\":\"succeeded\"", 1);
        assert!(job.contains("succeeded"), "the fixture job has a state");
        fs::write(&arch_1, job).unwrap();
        // The PR-state cache starts empty.
        let prs_dir = TempDir::new().unwrap();

        let engine = Engine::open(EngineConfig {
            root: root.clone(),
            state_dir: tree.path().join("state"),
            clock: Arc::new(FixedClock(
                Utc.with_ymd_and_hms(2026, 12, 23, 3, 0, 0).unwrap(),
            )),
            settings: LambertSettings::default(),
        })
        .expect("the engine opens");
        let host = Arc::new(LambertHost::new(
            engine,
            Availability::Available,
            JobHistory::new(mother),
            FingerprintCache::default(),
            None,
            PrStateCache::open(prs_dir.path()),
            self.api,
            self.processes,
        ));

        let sessions = TempDir::new().unwrap();
        let (broadcast_tx, bcast) = broadcast::channel(16);
        let mut state = McpSharedState::for_daemon(DaemonMcpBackend {
            pane_registry: Arc::new(std::sync::Mutex::new(PaneRegistry::in_memory())),
            session_mgr: Arc::new(std::sync::Mutex::new(SessionManager::with_store_path(
                sessions.path().join("sessions.json"),
            ))),
            broadcast_tx,
            perri: PerriDaemonState::default(),
            decisions: Arc::new(std::sync::Mutex::new(DecisionRegistry::default())),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        });
        state.lambert = Some(host);
        state.caller = caller(300);
        let (jobs_tx, jobs_rx) = watch::channel(Vec::<MotherJob>::new());
        state.mother_jobs_rx = jobs_rx;

        World {
            tree,
            _prs_dir: prs_dir,
            _sessions: sessions,
            _bcast: bcast,
            _jobs_tx: jobs_tx,
            state,
        }
    }
}

impl World {
    fn root(&self) -> PathBuf {
        self.tree.path().join("root")
    }

    /// A path under the lambert root.
    fn file(&self, rel: &str) -> PathBuf {
        self.root().join(rel)
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.file(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
    }

    /// Call `name` as the session `PTY` and return the tool's JSON answer.
    async fn call(&self, name: &str, args: Value) -> Value {
        match dispatch(name, Some(&args), &self.state, Some(PTY)).await {
            ToolResult::Ok(content) => {
                let text = content
                    .first()
                    .and_then(|c| c["text"].as_str())
                    .unwrap_or_else(|| panic!("{name}: no text content in {content:?}"));
                serde_json::from_str(text)
                    .unwrap_or_else(|e| panic!("{name}: the text is not JSON ({e}): {text}"))
            }
            ToolResult::UnknownTool(n) => panic!("{name}: UnknownTool({n})"),
            ToolResult::Forbidden(m) => panic!("{name}: Forbidden({m})"),
            ToolResult::TerminalForbidden { name: n, .. } => {
                panic!("{name}: TerminalForbidden({n})")
            }
        }
    }

    /// Make the first call, so the engine's own bookkeeping on first contact
    /// with the tree (it keeps each task's `status:` line in step with the
    /// computed status, e.g. `demo.task-a` is `in-progress` because the live
    /// fixture job `job-live-1` runs on it) has happened before a test
    /// snapshots the files.
    async fn settle(&self) {
        assert_ok(&self.call("lambert.list", json!({})).await);
    }

    /// A plan under `docs/plans` that names the unregistered PRD `notes` and
    /// opens with the same heading as the archived job `job-arch-1`'s plan, so
    /// that job reaches `notes` through it.
    fn add_plan_for_notes(&self) {
        let dir = self.file("docs/plans");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("notes-plan.md"),
            "# Ship the demo task A\n\nPRD: docs/prds/notes.md\n\nThe plan that ships the notes.\n",
        )
        .unwrap();
    }
}

fn error_code(answer: &Value) -> Option<&str> {
    answer.get("error").and_then(Value::as_str)
}

#[track_caller]
fn assert_error(answer: &Value, code: &str) {
    assert_eq!(error_code(answer), Some(code), "{answer}");
}

#[track_caller]
fn assert_ok(answer: &Value) {
    assert!(error_code(answer).is_none(), "an error answer: {answer}");
}

/// Every file under `dir`, by path, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), out);
            } else {
                out.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

/// What follows a node file's front-matter block.
fn body_of(text: &str) -> &str {
    let rest = text
        .strip_prefix("---\n")
        .unwrap_or_else(|| panic!("no front matter: {text}"));
    let end = rest
        .find("\n---\n")
        .unwrap_or_else(|| panic!("unclosed front matter: {text}"));
    &rest[end + "\n---\n".len()..]
}

fn pr_entry<'a>(answer: &'a Value, url: &str) -> &'a Value {
    answer["prs"]
        .as_array()
        .expect("`prs` on a node answer")
        .iter()
        .find(|p| p["url"] == url)
        .unwrap_or_else(|| panic!("{url} is not among the linked prs: {}", answer["prs"]))
}

/// GitHub's answer for the one PR of the rig: `job-arch-1`'s, merged.
fn merged_arch_pr() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": {
            "rateLimit": {"cost": 1, "remaining": 4990, "limit": 5000, "resetAt": "2026-12-25T20:00:00Z"},
            "p0": { "pullRequest": {
                "number": 101,
                "title": "Ship the demo task A (from GitHub)",
                "state": "MERGED",
                "merged": true,
                "mergedAt": "2026-11-02T10:30:00Z",
                "updatedAt": "2026-11-02T10:30:00Z",
                "url": ARCH_PR_URL,
            }},
        }
    }))
}

async fn github_with(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

async fn requests_seen(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .len()
}

// ═════════════════════════════════════════════════════════════════════════════
// NW-2  node_create and node_update
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn node_create_makes_a_child_task_file_at_the_path_get_reports() {
    let w = Build::new().build();
    w.settle().await;
    let before = snapshot(&w.root());

    let created = w
        .call(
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

    assert_ok(&created);
    assert_eq!(created["node_id"], "demo.task-c", "{created}");
    let got = w
        .call("lambert.get", json!({"node_id": "demo.task-c"}))
        .await;
    assert_ok(&got);
    assert_eq!(got["node_id"], "demo.task-c", "{got}");
    assert_eq!(got["parent_id"], "demo", "{got}");
    assert_eq!(got["grain"], "task", "{got}");

    let reported = PathBuf::from(got["path"].as_str().expect("a path"));
    assert!(
        reported.starts_with(w.root()),
        "{} is under the lambert root",
        reported.display()
    );
    let text = fs::read_to_string(&reported)
        .unwrap_or_else(|e| panic!("the reported path {} exists: {e}", reported.display()));
    assert!(text.contains("node_id: demo.task-c"), "{text}");
    assert!(text.contains("parent_id: demo"), "{text}");
    assert_eq!(
        body_of(&text),
        "# Task C\n\nDo the C work.\n",
        "the body is the title heading and the body asked for, and nothing else"
    );

    // Nothing else changed: only the new file is new, every old file is as it was.
    let after = snapshot(&w.root());
    for (file, bytes) in &before {
        assert_eq!(
            after.get(file),
            Some(bytes),
            "{} must be byte-identical",
            file.display()
        );
    }
    let added: Vec<_> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(added, [&reported], "exactly one file was added");
}

#[tokio::test]
async fn node_update_declares_a_task_blocked_on_the_operator_with_a_reason() {
    let w = Build::new().build();
    w.settle().await;
    let rel = ".claude/lambert/nodes/demo/demo.task-b.md";
    let before = w.read(rel);
    let others_before = (
        w.read(".claude/lambert/nodes/demo/demo.task-a.md"),
        w.read("docs/prds/demo.md"),
        w.read("docs/prds/notes.md"),
    );
    let reason = "Waiting on the operator to choose the B approach";

    let updated = w
        .call(
            "lambert.node_update",
            json!({
                "node_id": "demo.task-b",
                "status": "blocked",
                "blocked_on": ["operator"],
                "blocked_reason": reason,
            }),
        )
        .await;

    assert_ok(&updated);
    let got = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;
    assert_eq!(got["status"], "blocked", "{got}");
    assert_eq!(got["operator_question"], reason, "{got}");
    let after = w.read(rel);
    assert!(after.contains("operator"), "{after}");
    assert!(after.contains(reason), "{after}");
    assert_ne!(before, after, "the node file changed");
    assert_eq!(
        body_of(&before),
        body_of(&after),
        "the markdown body is byte-identical"
    );
    assert_eq!(
        others_before,
        (
            w.read(".claude/lambert/nodes/demo/demo.task-a.md"),
            w.read("docs/prds/demo.md"),
            w.read("docs/prds/notes.md"),
        ),
        "no other file changed"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NW-3  node_link
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn node_link_accepts_a_job_that_only_the_mother_archive_knows() {
    let w = Build::new().build();
    let rel = ".claude/lambert/nodes/demo/demo.task-a.md";
    let before = w.read(rel);

    let answer = w
        .call(
            "lambert.node_link",
            json!({"node_id": "demo.task-a", "mother_job": "job-arch-1"}),
        )
        .await;

    assert_ok(&answer);
    assert_eq!(answer["changed"], true, "{answer}");
    let after = w.read(rel);
    assert!(after.contains("job-arch-1"), "the link is stored: {after}");
    assert_eq!(body_of(&before), body_of(&after), "the body is untouched");
}

#[tokio::test]
async fn node_link_of_an_unknown_job_is_job_not_found_and_writes_nothing() {
    let w = Build::new().build();
    w.settle().await;
    let before = snapshot(w.tree.path());

    let answer = w
        .call(
            "lambert.node_link",
            json!({"node_id": "demo.task-a", "mother_job": "job-no-such-job"}),
        )
        .await;

    assert_error(&answer, "job_not_found");
    assert_eq!(before, snapshot(w.tree.path()), "nothing on disk changed");
}

#[tokio::test]
async fn node_link_stores_a_pull_request_given_as_owner_repo_number_as_its_url() {
    let w = Build::new().build();

    let answer = w
        .call(
            "lambert.node_link",
            json!({"node_id": "demo.task-b", "pr": "o/r#5"}),
        )
        .await;

    assert_ok(&answer);
    let url = "https://github.com/o/r/pull/5";
    assert_eq!(pr_entry(&answer, url)["url"], url);
    let stored = w.read(".claude/lambert/nodes/demo/demo.task-b.md");
    assert!(stored.contains(url), "stored as the full URL: {stored}");
    assert!(!stored.contains("o/r#5"), "not as typed: {stored}");
}

// ═════════════════════════════════════════════════════════════════════════════
// NW-4  resolve
// ═════════════════════════════════════════════════════════════════════════════

/// Add a third sibling, `demo.task-c`, that touches the same file as
/// `demo.task-b` (`src/b.rs`): a file conflict between two siblings that have
/// not started. (`demo.task-a` is `in-progress`: the live fixture job
/// `job-live-1` runs on it, and a started task cannot be reordered.)
fn add_task_colliding_with_b(w: &World) {
    let b = w.read(".claude/lambert/nodes/demo/demo.task-b.md");
    let c = b
        .replace("demo.task-b", "demo.task-c")
        .replace("Task B", "Task C")
        .replace("B work", "C work");
    assert!(c.contains("touches: [src/b.rs]"), "{c}");
    fs::write(w.file(".claude/lambert/nodes/demo/demo.task-c.md"), c).unwrap();
}

#[tokio::test]
async fn resolve_reorder_writes_both_nodes_and_conflicts_then_shows_it_resolved() {
    let w = Build::new().build();
    add_task_colliding_with_b(&w);
    let b = ".claude/lambert/nodes/demo/demo.task-b.md";
    let c = ".claude/lambert/nodes/demo/demo.task-c.md";

    let seen = w
        .call("lambert.conflicts", json!({"node_id": "demo"}))
        .await;
    assert_ok(&seen);
    assert_eq!(seen["unresolved"], 1, "the collision is there: {seen}");
    let (b_before, c_before) = (w.read(b), w.read(c));

    let resolved = w
        .call(
            "lambert.resolve",
            json!({
                "node_id": "demo",
                "kind": "reorder",
                "between": ["demo.task-b", "demo.task-c"],
                "first": "demo.task-b",
            }),
        )
        .await;

    assert_ok(&resolved);
    let changed: Vec<&str> = resolved["changed"]
        .as_array()
        .expect("the ids written")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        changed.contains(&"demo.task-b") && changed.contains(&"demo.task-c"),
        "both nodes are written: {resolved}"
    );
    let (b_after, c_after) = (w.read(b), w.read(c));
    assert_ne!(b_before, b_after, "task-b was written");
    assert_ne!(c_before, c_after, "task-c was written");
    assert_eq!(body_of(&b_before), body_of(&b_after));
    assert_eq!(body_of(&c_before), body_of(&c_after));

    let after = w
        .call("lambert.conflicts", json!({"node_id": "demo"}))
        .await;
    assert_ok(&after);
    assert_eq!(after["unresolved"], 0, "{after}");
    let conflicts = after["conflicts"].as_array().expect("a conflict list");
    assert_eq!(conflicts.len(), 1, "the conflict is still shown: {after}");
    assert_eq!(conflicts[0]["kind"], "file", "{after}");
    assert_eq!(conflicts[0]["resolution"]["kind"], "reorder", "{after}");
    assert_eq!(
        conflicts[0]["resolution"]["first"], "demo.task-b",
        "{after}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NW-5  backfill
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn backfill_proposes_done_for_a_prd_whose_archived_job_has_a_merged_pr_and_writes_nothing() {
    let github = github_with(merged_arch_pr()).await;
    let w = Build::new().github(api_factory(&github)).build();
    w.add_plan_for_notes();
    w.settle().await;
    let before = snapshot(&w.root());

    let answer = w.call("lambert.backfill", json!({})).await;

    assert_ok(&answer);
    assert!(
        requests_seen(&github).await >= 1,
        "the host pulled the PR state from GitHub before proposing"
    );
    let proposals = answer["proposals"].as_array().expect("proposals");
    assert_eq!(proposals.len(), 1, "{answer}");
    let proposal = &proposals[0];
    assert!(
        proposal["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("docs/prds/notes.md")),
        "{answer}"
    );
    assert_eq!(proposal["front_matter"]["node_id"], "notes", "{answer}");
    assert_eq!(
        proposal["front_matter"]["status"], "done",
        "the job succeeded and GitHub says its PR is merged: {answer}"
    );
    assert_eq!(proposal["linked_jobs"], 1, "{answer}");
    assert_eq!(
        proposal["front_matter"]["plan_docs"],
        json!(["docs/plans/notes-plan.md"]),
        "{answer}"
    );
    assert_eq!(before, snapshot(&w.root()), "a proposal writes nothing");
}

#[tokio::test]
async fn backfill_without_a_github_client_proposes_from_the_cache_alone() {
    let w = Build::new().no_github_token().build();
    w.add_plan_for_notes();
    w.settle().await;
    let before = snapshot(&w.root());

    let answer = w.call("lambert.backfill", json!({})).await;

    assert_ok(&answer);
    let proposal = &answer["proposals"][0];
    assert_eq!(proposal["linked_jobs"], 1, "{answer}");
    assert_ne!(
        proposal["front_matter"]["status"], "done",
        "the PR's merge is not known, so the work is not called done: {answer}"
    );
    assert_eq!(before, snapshot(&w.root()), "a proposal writes nothing");
}

#[tokio::test]
async fn backfill_apply_pulls_pr_states_first_writes_front_matter_and_undo_restores_the_bytes() {
    let github = github_with(merged_arch_pr()).await;
    let w = Build::new().github(api_factory(&github)).build();
    w.add_plan_for_notes();
    w.settle().await;
    let before = snapshot(&w.root());
    let notes_before = fs::read(w.file("docs/prds/notes.md")).unwrap();

    // Apply straight away: no earlier propose has warmed the PR-state cache.
    let applied = w.call("lambert.backfill", json!({"apply": true})).await;

    assert_ok(&applied);
    assert!(
        requests_seen(&github).await >= 1,
        "the host pulled the PR state from GitHub before applying"
    );
    let written = applied["written"].as_array().expect("written");
    assert_eq!(written.len(), 1, "{applied}");
    assert_eq!(written[0]["node_id"], "notes", "{applied}");
    let id = applied["backfill_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a backfill_id: {applied}"))
        .to_string();

    let notes_after = fs::read(w.file("docs/prds/notes.md")).unwrap();
    assert!(notes_after.starts_with(b"---\n"), "front matter was added");
    assert!(
        notes_after.ends_with(&notes_before),
        "the PRD's own text follows the block, byte for byte"
    );
    let got = w.call("lambert.get", json!({"node_id": "notes"})).await;
    assert_ok(&got);
    assert_eq!(got["status"], "done", "{got}");

    let undone = w.call("lambert.backfill", json!({"undo": id})).await;

    assert_ok(&undone);
    assert_eq!(
        undone["restored"].as_array().map(Vec::len),
        Some(1),
        "{undone}"
    );
    assert_eq!(
        fs::read(w.file("docs/prds/notes.md")).unwrap(),
        notes_before,
        "the PRD is as it was"
    );
    assert_eq!(
        before,
        snapshot(&w.root()),
        "every file under the root is byte-identical to before the backfill"
    );
}

#[tokio::test]
async fn backfill_undo_does_not_ask_github_anything() {
    let github = github_with(merged_arch_pr()).await;
    let w = Build::new().github(api_factory(&github)).build();
    w.add_plan_for_notes();

    let answer = w
        .call("lambert.backfill", json!({"undo": "bf-no-such-backfill"}))
        .await;

    assert_error(&answer, "not_found");
    assert_eq!(requests_seen(&github).await, 0, "undo never reaches GitHub");
}

// ═════════════════════════════════════════════════════════════════════════════
// NW-6  a Mother worker may not write
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_mother_worker_is_refused_every_write_form_and_nothing_changes() {
    let github = github_with(merged_arch_pr()).await;
    let w = Build::new().worker().github(api_factory(&github)).build();
    w.add_plan_for_notes();
    let before = snapshot(w.tree.path());

    let calls = [
        (
            "lambert.node_create",
            json!({
                "parent_id": "demo",
                "node_id": "demo.task-c",
                "title": "Task C",
                "grain": "task",
                "approach": {
                    "summary": "Do the C work in one pass.",
                    "commits_to": ["one pass"],
                    "touches": ["src/c.rs"],
                },
                "done_when": "The C work is done.",
            }),
        ),
        (
            "lambert.node_update",
            json!({"node_id": "demo.task-a", "title": "Renamed"}),
        ),
        (
            "lambert.node_link",
            json!({"node_id": "demo.task-a", "mother_job": "job-arch-1"}),
        ),
        (
            "lambert.node_unlink",
            json!({"node_id": "demo.task-a", "mother_job": "job-arch-1"}),
        ),
        (
            "lambert.resolve",
            json!({
                "node_id": "demo",
                "kind": "reorder",
                "between": ["demo.task-a", "demo.task-b"],
                "first": "demo.task-a",
            }),
        ),
        ("lambert.backfill", json!({"apply": true})),
        ("lambert.backfill", json!({"undo": "x"})),
        ("lambert.job_plan", json!({"node_id": "demo.task-b"})),
        (
            "lambert.join_settle",
            json!({"node_id": "demo", "join": "made_twice:x", "answer": "separate", "reason": "two things"}),
        ),
    ];
    for (name, args) in calls {
        let answer = w.call(name, args.clone()).await;
        assert_error(&answer, "not_permitted");
        assert_eq!(
            before,
            snapshot(w.tree.path()),
            "{name} {args} changed a file"
        );
    }
    assert_eq!(
        requests_seen(&github).await,
        0,
        "a refused call does not reach GitHub"
    );
}

#[tokio::test]
async fn a_mother_worker_can_still_read_and_ask_for_a_backfill_proposal() {
    let w = Build::new().worker().build();
    w.add_plan_for_notes();

    let list = w.call("lambert.list", json!({})).await;
    assert_ok(&list);
    assert!(
        list["nodes"].as_array().is_some_and(|n| !n.is_empty()),
        "{list}"
    );

    let got = w.call("lambert.get", json!({"node_id": "demo"})).await;
    assert_ok(&got);
    assert_eq!(got["node_id"], "demo", "{got}");

    let conflicts = w
        .call("lambert.conflicts", json!({"node_id": "demo"}))
        .await;
    assert_ok(&conflicts);
    assert!(conflicts["conflicts"].is_array(), "{conflicts}");

    let proposal = w.call("lambert.backfill", json!({})).await;
    assert_ok(&proposal);
    assert!(
        proposal["proposals"]
            .as_array()
            .is_some_and(|p| p.len() == 1),
        "{proposal}"
    );
}
