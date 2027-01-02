//! Lambert slice NS3: the 17 `lambert.*` MCP tools, from the outside.
//!
//! The tools are thin wrappers over `lambert_core::ops`. Every call goes
//! through `nostromo::mcp::tools::dispatch` (and the tool list through
//! `tool_descriptors` / `tool_descriptors_for`), the way a connected agent
//! reaches them. A handler is: availability check, then the write guard when
//! the call writes, then the operation.
//!
//! What is pinned here (PRD "The tools", criteria 1-7, 53-58, 62, 63):
//!
//! * NS3-2  all 17 tools are listed, in the crate's order, with the crate's
//!   input schemas, and each is dispatched.
//! * NS3-3  `lambert.list` / `lambert.get` answer from the fixture tree: open
//!   roots without `children`, the front-matter-less PRD under
//!   `unregistered`, a real `path`, and `not_found` naming the closest id.
//! * NS3-4  `lambert.list` never touches the network; `lambert.get` refreshes
//!   the pull requests linked in its subtree from GitHub (a wiremock) and
//!   answers from cache when GitHub fails, stalls past five seconds, or
//!   is not configured.
//! * NS3-5  Without a Lambert host (not `nostromd`) or on a satellite every tool
//!   answers `not_on_this_host`, with the reason.
//! * NS3-6  A Mother worker's own session, an unknown caller and an unreadable
//!   process table may not write (`not_permitted`); reads are open to all;
//!   the guard runs before the operation's own argument check.
//! * NS3-7  A session a network peer is steering is offered no `lambert.*` tool
//!   and is refused every one.
//! * NS3-8  `lambert.frame` and `lambert.summarize_lineage` answer
//!   `not_supported` after their checks when the host has no framer (no
//!   `claude` CLI); `tests/lambert_framer_host.rs` covers them live.
//!
//! A tool's answer, success or failure, is the JSON text of the single content
//! item of a `ToolResult::Ok`; a failure is an object with an `error` code.
//!
//! The static trees are the NS2 fixtures: `tests/fixtures/lambert/host/` (a
//! lambert root with a registered PRD `demo`, two ready tasks `demo.task-a` and
//! `demo.task-b`, and an unregistered PRD `notes`; plus an engine state dir) and
//! `tests/fixtures/lambert/mother_root/` (Mother's jobs: `job-live-1` is
//! `running` and its plan carries `Node: demo.task-a`). Every test works on a
//! temp copy. Nothing here touches `~/.mother`, `~/.nostromo`, the real process
//! table, the real network or the process environment.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use lambert_core::clock::FixedClock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use lambert_core::ops;
use nostromo::approvals::guard::ProcessTable;
use nostromo::config::DaemonMode;
use nostromo::data::authored_prs::github::Api;
use nostromo::data::pr_states::PrStateCache;
use nostromo::env_access::broker::ProcessSource;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::SessionManager;
use nostromo::lambert_host::{ApiFactory, Availability, LambertHost};
use nostromo::mcp::tools::{dispatch, tool_descriptors, tool_descriptors_for, ToolResult};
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

/// The session tag every call comes from unless a test says otherwise.
const PTY: &str = "cody-lambert";

const PR_URL: &str = "https://github.com/acme/widgets/pull/7";

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn mother_root() -> PathBuf {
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

fn unreadable() -> ProcessSource {
    Arc::new(|| None)
}

fn caller(pid: i32) -> OfferCaller {
    OfferCaller {
        conn: 7,
        pid: Some(pid),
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
/// fixture tree, built the way a test needs.
struct World {
    tree: TempDir,
    prs_dir: TempDir,
    _sessions: TempDir,
    _bcast: broadcast::Receiver<nostromo::ipc::protocol::ServerMsg>,
    _jobs_tx: watch::Sender<Vec<MotherJob>>,
    state: McpSharedState,
}

struct Build {
    availability: Availability,
    processes: ProcessSource,
    caller: OfferCaller,
    api: Option<ApiFactory>,
    /// Link `PR_URL` from `demo.task-b`'s front matter.
    link_pr: bool,
    /// Seed the PR-state cache with `PR_URL` as an `open` entry fetched long ago
    /// (so it is stale and carries a recognisable cached title).
    cached_open: bool,
    /// The PR-state cache's file, written before the host opens it.
    pr_states: Option<Value>,
    live: Vec<MotherJob>,
    with_host: bool,
}

impl Build {
    /// An available host and an ordinary (human) caller at pid 300.
    fn new() -> Build {
        Build {
            availability: Availability::Available,
            processes: source_of(interactive()),
            caller: caller(300),
            api: None,
            link_pr: false,
            cached_open: false,
            pr_states: None,
            live: vec![],
            with_host: true,
        }
    }

    fn worker(mut self) -> Build {
        self.processes = source_of(worker());
        self
    }

    fn unknown_pid(mut self) -> Build {
        self.caller = OfferCaller::unknown();
        self
    }

    fn unreadable_table(mut self) -> Build {
        self.processes = unreadable();
        self
    }

    fn satellite(mut self) -> Build {
        self.availability = Availability::resolve(
            DaemonMode::Satellite,
            "ws://primary.example:47101",
            Path::new("/nowhere"),
            false,
        );
        self
    }

    fn no_host(mut self) -> Build {
        self.with_host = false;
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

    fn pr_linked(mut self) -> Build {
        self.link_pr = true;
        self
    }

    fn pr_cached_open(mut self) -> Build {
        self.link_pr = true;
        self.cached_open = true;
        self
    }

    fn live_jobs(mut self, jobs: Vec<MotherJob>) -> Build {
        self.live = jobs;
        self
    }

    fn build(self) -> World {
        let tree = TempDir::new().unwrap();
        copy_tree(&host_fixture(), tree.path());
        let root = tree.path().join("root");
        if self.link_pr {
            let task_b = root.join(".claude/lambert/nodes/demo/demo.task-b.md");
            let text = fs::read_to_string(&task_b).unwrap();
            let linked = text.replacen(
                "parent_id: demo\n",
                &format!("parent_id: demo\nprs: [\"{PR_URL}\"]\n"),
                1,
            );
            assert_ne!(text, linked, "the fixture task has a parent_id line");
            fs::write(&task_b, linked).unwrap();
        }
        let prs_dir = TempDir::new().unwrap();
        if let Some(states) = &self.pr_states {
            fs::write(prs_dir.path().join("pr-states.json"), states.to_string()).unwrap();
        }
        if self.cached_open {
            let seeded = json!({
                PR_URL: {
                    "url": PR_URL,
                    "number": 7,
                    "repo": "acme/widgets",
                    "title": "Widget cache (cached)",
                    "status": "open",
                    "merged_at": null,
                    "updated_at": null,
                    "fetched_at": "2020-01-01T00:00:00Z",
                }
            });
            fs::write(prs_dir.path().join("pr-states.json"), seeded.to_string()).unwrap();
        }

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
            self.availability,
            JobHistory::new(mother_root()),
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
        if self.with_host {
            state.lambert = Some(host);
        }
        state.caller = self.caller;
        let (jobs_tx, jobs_rx) = watch::channel(self.live);
        state.mother_jobs_rx = jobs_rx;

        World {
            tree,
            prs_dir,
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

    /// Call `name` as the session `PTY` and return the tool's JSON answer.
    async fn call(&self, name: &str, args: Value) -> Value {
        self.call_as(name, args, PTY).await
    }

    async fn call_as(&self, name: &str, args: Value, pty: &str) -> Value {
        match dispatch(name, Some(&args), &self.state, Some(pty)).await {
            ToolResult::Ok(content) => {
                let text = content
                    .first()
                    .and_then(|c| c["text"].as_str())
                    .unwrap_or_else(|| panic!("{name}: no text content in {content:?}"));
                serde_json::from_str(text)
                    .unwrap_or_else(|e| panic!("{name}: the text is not JSON ({e}): {text}"))
            }
            other => panic!("{name}: expected an answer, got {}", describe(&other)),
        }
    }
}

fn describe(r: &ToolResult) -> String {
    match r {
        ToolResult::Ok(_) => "Ok".into(),
        ToolResult::UnknownTool(n) => format!("UnknownTool({n})"),
        ToolResult::Forbidden(m) => format!("Forbidden({m})"),
        ToolResult::TerminalForbidden { name, .. } => format!("TerminalForbidden({name})"),
    }
}

fn error_code(answer: &Value) -> Option<&str> {
    answer.get("error").and_then(Value::as_str)
}

#[track_caller]
fn assert_error(answer: &Value, code: &str) {
    assert_eq!(error_code(answer), Some(code), "{answer}");
}

/// Is the answer anything but a `not_permitted` refusal?
fn is_permitted(answer: &Value) -> bool {
    error_code(answer) != Some("not_permitted")
}

fn node_ids(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .expect("an array of rows")
        .iter()
        .map(|r| r["node_id"].as_str().expect("a node_id"))
        .collect()
}

fn pr_entry<'a>(answer: &'a Value, url: &str) -> &'a Value {
    answer["prs"]
        .as_array()
        .expect("`prs` on a node answer")
        .iter()
        .find(|p| p["url"] == url)
        .unwrap_or_else(|| panic!("{url} is not among the linked prs: {}", answer["prs"]))
}

/// A valid argument object for each tool that writes (or, for `frame`, counts
/// as writing), as far as the descriptor's schema goes.
fn write_calls() -> Vec<(&'static str, Value)> {
    vec![
        (
            "lambert.node_create",
            json!({"parent_id": "demo", "title": "New task", "grain": "task"}),
        ),
        (
            "lambert.node_update",
            json!({"node_id": "demo.task-a", "title": "Renamed"}),
        ),
        (
            "lambert.node_link",
            json!({"node_id": "demo.task-a", "pr": "acme/widgets#7"}),
        ),
        (
            "lambert.node_unlink",
            json!({"node_id": "demo.task-a", "pr": "acme/widgets#7"}),
        ),
        (
            "lambert.resolve",
            json!({"node_id": "demo", "kind": "accept", "between": ["demo.task-a", "demo.task-b"]}),
        ),
        ("lambert.backfill", json!({"apply": true})),
        ("lambert.backfill", json!({"undo": "batch-1"})),
        ("lambert.frame", json!({"node_id": "demo"})),
        ("lambert.job_plan", json!({"node_id": "demo.task-b"})),
        (
            "lambert.join_settle",
            json!({"node_id": "demo", "join": "made_twice:x", "answer": "separate", "reason": "two things"}),
        ),
    ]
}

/// A valid argument object for each tool that only reads.
fn read_calls() -> Vec<(&'static str, Value)> {
    vec![
        ("lambert.list", json!({})),
        ("lambert.get", json!({"node_id": "demo"})),
        ("lambert.register", json!({"path": "docs/prds/demo.md"})),
        ("lambert.conflicts", json!({"node_id": "demo"})),
        ("lambert.lineage", json!({"node_id": "demo"})),
        (
            "lambert.session_log",
            json!({"session_id": "no-such-session"}),
        ),
        ("lambert.summarize_lineage", json!({"node_id": "demo"})),
        ("lambert.joins", json!({"node_id": "demo"})),
        // Without `apply` or `undo`, backfill only proposes.
        ("lambert.backfill", json!({})),
    ]
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-2  the 17 tools are listed and dispatched
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn all_seventeen_lambert_tools_are_listed_in_the_crates_order_with_the_crates_schemas() {
    let listed: Vec<Value> = tool_descriptors()
        .into_iter()
        .filter(|d| {
            d["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("lambert."))
        })
        .collect();
    let want = ops::descriptors();

    assert_eq!(listed.len(), 17, "{listed:?}");
    assert_eq!(want.len(), 17);
    for (got, want) in listed.iter().zip(&want) {
        assert_eq!(got["name"], want.name);
        assert_eq!(
            got["inputSchema"], want.input_schema,
            "the input schema of {}",
            want.name
        );
        assert!(
            got["description"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty()),
            "{} has a description",
            want.name
        );
    }
    let names: Vec<&str> = listed.iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names, ops::NAMES.to_vec(), "in the crate's order");
}

#[tokio::test]
async fn every_lambert_tool_is_a_known_tool_to_dispatch() {
    let w = Build::new().build();

    for name in ops::NAMES {
        // `{}` is a valid or an invalid argument object depending on the tool;
        // either way the tool exists and answers.
        match dispatch(name, Some(&json!({})), &w.state, Some(PTY)).await {
            ToolResult::Ok(_) => {}
            other => panic!("{name}: expected an answer, got {}", describe(&other)),
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-3  list and get over the fixture tree
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn list_returns_the_open_roots_without_children() {
    let w = Build::new().build();

    let answer = w.call("lambert.list", json!({})).await;

    assert_eq!(node_ids(&answer["nodes"]), ["demo"], "{answer}");
    for row in answer["nodes"].as_array().unwrap() {
        assert!(
            row.get("children").is_none(),
            "no children by default: {row}"
        );
    }
}

#[tokio::test]
async fn list_reports_a_prd_without_front_matter_as_unregistered() {
    let w = Build::new().build();

    let answer = w.call("lambert.list", json!({})).await;

    let unregistered = answer["unregistered"]
        .as_array()
        .expect("an unregistered list");
    assert_eq!(unregistered.len(), 1, "{answer}");
    assert!(
        unregistered[0]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("docs/prds/notes.md")),
        "{answer}"
    );
    // It is not a node, and Lambert did not write to it.
    assert!(!node_ids(&answer["nodes"]).contains(&"notes"));
    let notes = fs::read_to_string(w.root().join("docs/prds/notes.md")).unwrap();
    assert!(!notes.starts_with("---"), "{notes}");
}

#[tokio::test]
async fn list_honours_its_arguments() {
    let w = Build::new().build();

    let flat = w.call("lambert.list", json!({"flat": true})).await;

    let mut ids = node_ids(&flat["nodes"]);
    ids.sort_unstable();
    assert_eq!(ids, ["demo", "demo.task-a", "demo.task-b"], "{flat}");
}

#[tokio::test]
async fn an_unknown_argument_is_invalid_args() {
    let w = Build::new().build();

    let answer = w.call("lambert.list", json!({"bogus": 1})).await;

    assert_error(&answer, "invalid_args");
}

#[tokio::test]
async fn get_returns_the_node_with_a_path_that_names_its_file() {
    let w = Build::new().build();

    let answer = w.call("lambert.get", json!({"node_id": "demo"})).await;

    assert_eq!(answer["node_id"], "demo", "{answer}");
    let path = PathBuf::from(answer["path"].as_str().expect("a path"));
    assert!(path.is_file(), "{} exists", path.display());
    assert!(path.ends_with("docs/prds/demo.md"), "{}", path.display());
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("node_id: demo"),
        "the file is the node's: {text}"
    );
}

#[tokio::test]
async fn get_of_a_task_returns_its_own_file() {
    let w = Build::new().build();

    let answer = w
        .call("lambert.get", json!({"node_id": "demo.task-a"}))
        .await;

    assert_eq!(answer["node_id"], "demo.task-a", "{answer}");
    let path = PathBuf::from(answer["path"].as_str().expect("a path"));
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("node_id: demo.task-a"),
        "{}",
        path.display()
    );
}

#[tokio::test]
async fn get_of_an_unknown_id_is_not_found_and_names_the_closest_node() {
    let w = Build::new().build();

    let answer = w
        .call("lambert.get", json!({"node_id": "demo.tsk-a"}))
        .await;

    assert_error(&answer, "not_found");
    assert_eq!(answer["closest"], "demo.task-a", "{answer}");
}

#[tokio::test]
async fn get_without_its_required_node_id_is_invalid_args() {
    let w = Build::new().build();

    let answer = w.call("lambert.get", json!({})).await;

    assert_error(&answer, "invalid_args");
}

#[tokio::test]
async fn a_job_in_the_live_feed_decides_its_tasks_status_in_get() {
    // The fixture's history has job-live-1 running, and its plan names
    // demo.task-a. The live feed is fresher than the history record.
    let quiet = Build::new().build();
    let failed = Build::new()
        .live_jobs(vec![live_job("job-live-1", "failed")])
        .build();

    let before = quiet
        .call("lambert.get", json!({"node_id": "demo.task-a"}))
        .await;
    let after = failed
        .call("lambert.get", json!({"node_id": "demo.task-a"}))
        .await;

    assert_eq!(before["status"], "in-progress", "{before}");
    assert_eq!(after["status"], "blocked", "{after}");
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-4  the network: list never, get with a five-second budget
// ═════════════════════════════════════════════════════════════════════════════

/// GitHub's answer for the one PR of the rig: merged.
fn merged_answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": {
            "rateLimit": {"cost": 1, "remaining": 4990, "limit": 5000, "resetAt": "2026-12-25T20:00:00Z"},
            "p0": { "pullRequest": {
                "number": 7,
                "title": "Widget cache (from GitHub)",
                "state": "MERGED",
                "merged": true,
                "mergedAt": "2026-12-22T10:00:00Z",
                "updatedAt": "2026-12-22T10:00:00Z",
                "url": PR_URL,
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

#[tokio::test]
async fn list_get_and_joins_never_read_a_pull_requests_contents() {
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    w.call("lambert.list", json!({"depth": "all"})).await;
    w.call("lambert.get", json!({"node_id": "demo"})).await;
    let joins = w.call("lambert.joins", json!({"node_id": "demo"})).await;

    assert!(error_code(&joins).is_none(), "{joins}");
    // The linked PR and the one the archived job of `demo.task-a` opened.
    assert_eq!(joins["counts"]["prs_not_checked"], 2, "{joins}");
    let contents: Vec<String> = github
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|r| r.url.path().to_owned())
        .filter(|p| p.contains("/pulls/"))
        .collect();
    assert!(contents.is_empty(), "{contents:?}");
}

#[tokio::test]
async fn list_makes_no_request_to_github_even_with_a_stale_linked_pr() {
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    let plain = w.call("lambert.list", json!({})).await;
    let deep = w.call("lambert.list", json!({"depth": "all"})).await;
    let flat = w.call("lambert.list", json!({"flat": true})).await;

    for answer in [&plain, &deep, &flat] {
        assert!(error_code(answer).is_none(), "{answer}");
    }
    assert_eq!(
        requests_seen(&github).await,
        0,
        "list must not reach GitHub"
    );
}

#[tokio::test]
async fn get_of_a_goal_refreshes_a_stale_pr_linked_below_it() {
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    // The PR is linked from demo.task-b; the ask is for its parent goal.
    let answer = w.call("lambert.get", json!({"node_id": "demo"})).await;

    assert!(error_code(&answer).is_none(), "{answer}");
    assert!(requests_seen(&github).await >= 1, "GitHub was asked");
    let kept: Value =
        serde_json::from_slice(&fs::read(w.prs_dir.path().join("pr-states.json")).unwrap())
            .unwrap();
    assert_eq!(kept[PR_URL]["status"], "merged", "{kept}");
}

#[tokio::test]
async fn get_of_the_task_reports_the_refreshed_state_of_its_stale_pr() {
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;

    assert!(requests_seen(&github).await >= 1, "GitHub was asked");
    let pr = pr_entry(&task, PR_URL);
    assert_eq!(pr["status"], "merged", "{task}");
    assert_eq!(pr["facts"]["title"], "Widget cache (from GitHub)", "{task}");
}

#[tokio::test]
async fn get_refreshes_a_linked_pr_that_was_never_cached() {
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_linked()
        .github(api_factory(&github))
        .build();

    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;

    let pr = pr_entry(&task, PR_URL);
    assert_eq!(pr["status"], "merged", "{task}");
    assert_eq!(pr["facts"]["title"], "Widget cache (from GitHub)", "{task}");
    assert!(
        w.prs_dir.path().join("pr-states.json").is_file(),
        "the refreshed state is kept for the next call"
    );
}

#[tokio::test]
async fn get_refreshes_only_the_requested_nodes_subtree_not_the_whole_tree() {
    // `PR_URL` hangs below `demo.task-b`; the fixture's own Mother history
    // links a different PR (o/r#101) to `demo.task-a`, so a request for that
    // one is legitimate. A request for `PR_URL` is not.
    let github = github_with(merged_answer()).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    let answer = w
        .call("lambert.get", json!({"node_id": "demo.task-a"}))
        .await;

    assert!(error_code(&answer).is_none(), "{answer}");
    for request in github.received_requests().await.unwrap() {
        let body = String::from_utf8_lossy(&request.body).to_string();
        assert!(
            !body.contains("widgets"),
            "asked about a PR outside the subtree: {body}"
        );
    }
}

#[tokio::test]
async fn get_answers_from_cache_when_github_fails() {
    let github = github_with(ResponseTemplate::new(500)).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;

    assert!(requests_seen(&github).await >= 1, "GitHub was asked");
    assert!(error_code(&task).is_none(), "{task}");
    let pr = pr_entry(&task, PR_URL);
    assert_eq!(pr["status"], "open", "the cached state: {task}");
    assert_eq!(pr["facts"]["title"], "Widget cache (cached)", "{task}");
}

/// Takes about five seconds: the refresh's whole budget.
#[tokio::test]
async fn get_answers_from_cache_when_github_stalls_past_five_seconds() {
    let github = github_with(merged_answer().set_delay(Duration::from_secs(120))).await;
    let w = Build::new()
        .pr_cached_open()
        .github(api_factory(&github))
        .build();

    let started = Instant::now();
    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;
    let took = started.elapsed();

    assert!(
        took < Duration::from_secs(60),
        "get waited {took:?} for a stalled GitHub"
    );
    assert!(error_code(&task).is_none(), "{task}");
    let pr = pr_entry(&task, PR_URL);
    assert_eq!(pr["status"], "open", "the cached state: {task}");
    assert_eq!(pr["facts"]["title"], "Widget cache (cached)", "{task}");
}

#[tokio::test]
async fn get_answers_from_cache_when_the_host_has_no_github_client() {
    let without_factory = Build::new().pr_cached_open().build();
    let without_token = Build::new().pr_cached_open().no_github_token().build();

    for w in [&without_factory, &without_token] {
        let task = w
            .call("lambert.get", json!({"node_id": "demo.task-b"}))
            .await;

        assert!(error_code(&task).is_none(), "{task}");
        let pr = pr_entry(&task, PR_URL);
        assert_eq!(pr["status"], "open", "{task}");
        assert_eq!(pr["facts"]["title"], "Widget cache (cached)", "{task}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-5  not on this host
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn without_a_lambert_host_every_tool_says_it_requires_nostromd() {
    let w = Build::new().no_host().build();

    for name in ops::NAMES {
        let answer = w.call(name, json!({})).await;

        assert_eq!(
            answer,
            json!({"error": "not_on_this_host", "detail": "requires nostromd"}),
            "{name}"
        );
    }
}

#[tokio::test]
async fn on_a_satellite_every_tool_names_the_primary() {
    let w = Build::new().satellite().build();

    for name in ops::NAMES {
        let answer = w.call(name, json!({})).await;

        assert_eq!(
            answer,
            json!({"error": "not_on_this_host", "detail": "the plan tree lives on primary.example"}),
            "{name}"
        );
    }
}

#[tokio::test]
async fn not_on_this_host_comes_before_the_write_guard_and_the_argument_check() {
    // A worker on a satellite calling a write with valid args, and with bad
    // args: the availability answer wins both times.
    let w = Build::new().satellite().worker().build();

    for (name, args) in write_calls() {
        assert_error(&w.call(name, args).await, "not_on_this_host");
    }
    assert_error(
        &w.call("lambert.node_create", json!({"bogus": 1})).await,
        "not_on_this_host",
    );
}

#[tokio::test]
async fn a_satellite_does_not_reach_the_engine_even_for_a_read_it_could_answer() {
    let w = Build::new().satellite().build();

    let answer = w.call("lambert.get", json!({"node_id": "demo"})).await;

    assert_error(&answer, "not_on_this_host");
    assert!(answer.get("path").is_none(), "{answer}");
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-6  the write guard
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_mother_workers_session_may_not_call_a_write_tool() {
    let w = Build::new().worker().build();

    for (name, args) in write_calls() {
        let answer = w.call(name, args.clone()).await;

        assert_error(&answer, "not_permitted");
        assert!(
            answer["detail"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty()),
            "{name} {args}: {answer}"
        );
    }
}

#[tokio::test]
async fn a_caller_the_daemon_cannot_identify_may_not_call_a_write_tool() {
    let no_pid = Build::new().unknown_pid().build();
    let no_table = Build::new().unreadable_table().build();
    let not_in_table = {
        let mut b = Build::new();
        b.caller = caller(4242); // alive nowhere: the table does not list it
        b.build()
    };

    for (who, w) in [
        ("no pid", &no_pid),
        ("unreadable process table", &no_table),
        ("pid not in the table", &not_in_table),
    ] {
        for (name, args) in write_calls() {
            let answer = w.call(name, args).await;

            assert_eq!(
                error_code(&answer),
                Some("not_permitted"),
                "{who}: {name}: {answer}"
            );
        }
    }
}

#[tokio::test]
async fn the_guard_runs_before_the_operations_own_argument_check() {
    let worker = Build::new().worker().build();
    let ordinary = Build::new().build();

    let refused = worker
        .call("lambert.node_create", json!({"bogus": 1}))
        .await;
    let invalid = ordinary
        .call("lambert.node_create", json!({"bogus": 1}))
        .await;

    assert_error(&refused, "not_permitted");
    assert_error(&invalid, "invalid_args");
}

#[tokio::test]
async fn an_ordinary_caller_gets_the_operations_own_answer_to_a_write() {
    let w = Build::new().build();

    let updated = w
        .call(
            "lambert.node_update",
            json!({"node_id": "demo.task-a", "title": "Renamed"}),
        )
        .await;

    assert!(error_code(&updated).is_none(), "{updated}");
    assert_eq!(updated["title"], "Renamed", "{updated}");
    let on_disk =
        fs::read_to_string(w.root().join(".claude/lambert/nodes/demo/demo.task-a.md")).unwrap();
    assert!(on_disk.contains("title: Renamed"), "{on_disk}");
}

#[tokio::test]
async fn an_ordinary_callers_invalid_write_gets_the_operations_error_not_a_refusal() {
    let w = Build::new().build();

    // Valid against the descriptor, wrong for the operation: a child needs an id.
    let created = w
        .call(
            "lambert.node_create",
            json!({"parent_id": "demo", "title": "New task", "grain": "task"}),
        )
        .await;
    let bad_args = w.call("lambert.node_link", json!({"bogus": 1})).await;

    assert_error(&created, "invalid_args");
    assert_error(&bad_args, "invalid_args");
}

#[tokio::test]
async fn an_ordinary_caller_is_never_refused_a_write_tool() {
    let w = Build::new().build();

    for (name, args) in write_calls() {
        let answer = w.call(name, args.clone()).await;

        assert!(is_permitted(&answer), "{name} {args}: {answer}");
        assert_ne!(
            error_code(&answer),
            Some("not_on_this_host"),
            "{name}: {answer}"
        );
    }
}

#[tokio::test]
async fn backfill_without_apply_or_undo_only_proposes_and_any_caller_may_ask() {
    let worker = Build::new().worker().build();
    let no_pid = Build::new().unknown_pid().build();
    let no_table = Build::new().unreadable_table().build();

    for w in [&worker, &no_pid, &no_table] {
        let answer = w.call("lambert.backfill", json!({})).await;

        assert!(is_permitted(&answer), "{answer}");
    }
}

#[tokio::test]
async fn backfill_with_apply_or_undo_is_a_write_and_is_guarded() {
    let w = Build::new().worker().build();

    for args in [
        json!({"apply": true}),
        json!({"apply": false}),
        json!({"undo": "batch-1"}),
    ] {
        let answer = w.call("lambert.backfill", args.clone()).await;

        assert_error(&answer, "not_permitted");
    }
}

#[tokio::test]
async fn the_read_tools_answer_a_worker_an_unknown_caller_and_an_unreadable_table() {
    let callers = [
        ("worker", Build::new().worker().build()),
        ("unknown pid", Build::new().unknown_pid().build()),
        (
            "unreadable process table",
            Build::new().unreadable_table().build(),
        ),
    ];

    for (who, w) in &callers {
        for (name, args) in read_calls() {
            let answer = w.call(name, args.clone()).await;

            assert!(is_permitted(&answer), "{who}: {name} {args}: {answer}");
        }
    }
}

#[tokio::test]
async fn a_worker_reads_the_tree_for_real() {
    // Not merely "not refused": the answers are the tree's.
    let w = Build::new().worker().build();

    let list = w.call("lambert.list", json!({})).await;
    let get = w
        .call("lambert.get", json!({"node_id": "demo.task-a"}))
        .await;
    let register = w
        .call("lambert.register", json!({"path": "docs/prds/demo.md"}))
        .await;
    let conflicts = w
        .call("lambert.conflicts", json!({"node_id": "demo"}))
        .await;

    assert_eq!(node_ids(&list["nodes"]), ["demo"], "{list}");
    assert_eq!(get["node_id"], "demo.task-a", "{get}");
    assert_eq!(register["node_id"], "demo", "{register}");
    assert!(error_code(&conflicts).is_none(), "{conflicts}");
}

#[tokio::test]
async fn a_refused_write_leaves_the_plan_tree_as_it_was() {
    let w = Build::new().worker().build();
    let before = snapshot(&w.root());

    for (name, args) in write_calls() {
        w.call(name, args).await;
    }

    assert_eq!(snapshot(&w.root()), before);
}

/// Every file under `dir` with its bytes, in path order.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), out);
            } else {
                out.push((e.path(), fs::read(e.path()).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-7  a network-driven session has no Lambert tools
// ═════════════════════════════════════════════════════════════════════════════

fn lambert_names(descriptors: &[Value]) -> Vec<String> {
    descriptors
        .iter()
        .filter_map(|d| d["name"].as_str())
        .filter(|n| n.starts_with("lambert."))
        .map(str::to_owned)
        .collect()
}

fn mark_network_driven(w: &World, tag: &str) {
    w.state
        .daemon
        .as_ref()
        .expect("a daemon-hosted state")
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_network_driven(tag);
}

#[tokio::test]
async fn an_ordinary_session_is_offered_all_seventeen_lambert_tools() {
    let w = Build::new().build();

    let offered = tool_descriptors_for(&w.state, Some("cody-ordinary")).await;

    let want: Vec<String> = ops::NAMES.iter().map(|n| n.to_string()).collect();
    assert_eq!(lambert_names(&offered), want);
}

#[tokio::test]
async fn a_network_driven_session_is_offered_no_lambert_tool_while_others_keep_them() {
    let w = Build::new().build();
    mark_network_driven(&w, "cody-driven");

    let driven = tool_descriptors_for(&w.state, Some("cody-driven")).await;
    let other = tool_descriptors_for(&w.state, Some("cody-other")).await;

    assert_eq!(lambert_names(&driven), Vec::<String>::new());
    assert_eq!(lambert_names(&other).len(), 17);
    // It still has the tools that are not the plan tree's.
    assert!(driven.iter().any(|d| d["name"] == "nostromo.get_self"));
}

#[tokio::test]
async fn a_network_driven_session_is_refused_every_lambert_tool_and_others_are_not() {
    let w = Build::new().build();
    mark_network_driven(&w, "cody-driven");

    for (name, args) in read_calls().into_iter().chain(write_calls()) {
        match dispatch(name, Some(&args), &w.state, Some("cody-driven")).await {
            ToolResult::Forbidden(_) => {}
            other => panic!("{name} for a network-driven session: {}", describe(&other)),
        }
        let control = w.call_as(name, args, "cody-other").await;
        assert!(
            error_code(&control) != Some("not_on_this_host"),
            "{name} stays available to an untouched session: {control}"
        );
    }
}

#[tokio::test]
async fn the_refusal_to_a_network_driven_session_does_not_depend_on_the_host() {
    // With no Lambert host at all the answer is still Forbidden, not
    // not_on_this_host: nothing about the plan tree is disclosed.
    let w = Build::new().no_host().build();
    mark_network_driven(&w, "cody-driven");

    for name in ops::NAMES {
        match dispatch(name, Some(&json!({})), &w.state, Some("cody-driven")).await {
            ToolResult::Forbidden(_) => {}
            other => panic!("{name}: {}", describe(&other)),
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// NS3-8  frame and summarize_lineage: a host with no framer
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn frame_and_summarize_lineage_say_not_supported_for_an_ordinary_caller() {
    let w = Build::new().build();

    let frame = w.call("lambert.frame", json!({"node_id": "demo"})).await;
    let summary = w
        .call("lambert.summarize_lineage", json!({"node_id": "demo"}))
        .await;

    assert_error(&frame, "not_supported");
    assert_error(&summary, "not_supported");
}

#[tokio::test]
async fn frame_from_a_workers_session_is_not_permitted_before_it_is_anything_else() {
    let w = Build::new().worker().build();

    let answer = w.call("lambert.frame", json!({"node_id": "demo"})).await;

    assert_error(&answer, "not_permitted");
}

#[tokio::test]
async fn summarize_lineage_is_a_read_so_a_workers_session_gets_not_supported() {
    let w = Build::new().worker().build();

    let answer = w
        .call("lambert.summarize_lineage", json!({"node_id": "demo"}))
        .await;

    assert_error(&answer, "not_supported");
}

#[tokio::test]
async fn frame_and_summarize_lineage_are_not_on_this_host_on_a_satellite() {
    let w = Build::new().satellite().build();

    let frame = w.call("lambert.frame", json!({"node_id": "demo"})).await;
    let summary = w
        .call("lambert.summarize_lineage", json!({"node_id": "demo"}))
        .await;

    assert_error(&frame, "not_on_this_host");
    assert_error(&summary, "not_on_this_host");
}

// ═════════════════════════════════════════════════════════════════════════════
// Done means the merged work is on the default branch
// ═════════════════════════════════════════════════════════════════════════════

/// The later pull request, linked by hand, that carries the work to `main`.
const CARRIER_URL: &str = "https://github.com/acme/widgets/pull/8";

/// GitHub where PR 7 was merged into `stack/part-1`, which has not reached
/// `main`, and PR 8 was merged into `main` a day later.
async fn github_with_a_stacked_pr() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = request.body_json().expect("a JSON body");
            let mut data = serde_json::Map::new();
            for line in body["query"].as_str().expect("a query").lines() {
                let Some((alias, rest)) = line.split_once(": repository(") else {
                    continue;
                };
                let number: u64 = rest
                    .split("pullRequest(number: ")
                    .nth(1)
                    .and_then(|r| r.split(')').next())
                    .and_then(|n| n.parse().ok())
                    .expect("a PR number");
                let (base, merged_at) = match number {
                    7 => ("stack/part-1", "2026-12-20T10:00:00Z"),
                    _ => ("main", "2026-12-21T10:00:00Z"),
                };
                data.insert(
                    alias.trim().to_owned(),
                    json!({"pullRequest": {
                        "number": number, "title": "Widget cache", "state": "MERGED",
                        "merged": true, "mergedAt": merged_at, "updatedAt": merged_at,
                        "url": format!("https://github.com/acme/widgets/pull/{number}"),
                        "baseRefName": base,
                        "mergeCommit": {"oid": format!("{number:040x}")},
                        "repository": {"defaultBranchRef": {"name": "main"}},
                    }}),
                );
            }
            ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "diverged"})))
        .mount(&server)
        .await;
    server
}

/// A job that finished its work with PR 7.
fn finished_job() -> MotherJob {
    serde_json::from_value(json!({
        "id": "job-stacked", "state": "succeeded", "title": "Do the B work",
        "repo": "demo", "created_at": "2026-12-20T09:00:00Z", "pr_url": PR_URL,
    }))
    .expect("a MotherJob")
}

/// `demo.task-b` is done by `job-stacked`; `demo.task-a` is abandoned, so the
/// goal `demo` is done exactly when task B is.
async fn link_the_finished_job(w: &World) {
    let task_a = w.root().join(".claude/lambert/nodes/demo/demo.task-a.md");
    let text = fs::read_to_string(&task_a).unwrap();
    fs::write(
        &task_a,
        text.replacen("status: ready", "status: abandoned", 1),
    )
    .unwrap();
    let linked = w
        .call(
            "lambert.node_link",
            json!({"node_id": "demo.task-b", "mother_job": "job-stacked"}),
        )
        .await;
    assert!(error_code(&linked).is_none(), "{linked}");
}

#[tokio::test]
async fn work_merged_into_another_branch_is_not_done_until_a_later_pr_carries_it_to_main() {
    let github = github_with_a_stacked_pr().await;
    let w = Build::new()
        .live_jobs(vec![finished_job()])
        .github(api_factory(&github))
        .build();
    link_the_finished_job(&w).await;

    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;
    let goal = w.call("lambert.get", json!({"node_id": "demo"})).await;

    for answer in [&task, &goal] {
        assert_ne!(answer["status"], "done", "{answer}");
        assert!(
            answer["not_done_because"].as_str().is_some_and(|why| why
                .starts_with("merged, not on main")
                && why.contains("stack/part-1")),
            "{answer}"
        );
    }

    let linked = w
        .call(
            "lambert.node_link",
            json!({"node_id": "demo.task-b", "pr": CARRIER_URL}),
        )
        .await;
    assert!(error_code(&linked).is_none(), "{linked}");
    let task = w
        .call("lambert.get", json!({"node_id": "demo.task-b"}))
        .await;
    let goal = w.call("lambert.get", json!({"node_id": "demo"})).await;

    for answer in [&task, &goal] {
        assert_eq!(answer["status"], "done", "{answer}");
        assert!(answer.get("not_done_because").is_none(), "{answer}");
    }
}

#[tokio::test]
async fn listing_asks_github_nothing_about_merged_prs_that_were_never_checked() {
    let github = github_with_a_stacked_pr().await;
    // As a daemon that never asked where a PR merged left it.
    let old = json!({ PR_URL: {
        "url": PR_URL, "number": 7, "repo": "acme/widgets", "title": "Widget cache",
        "status": "merged", "merged_at": "2026-12-20T10:00:00Z", "updated_at": null,
        "fetched_at": "2020-01-01T00:00:00Z",
    }});
    let mut build = Build::new()
        .live_jobs(vec![finished_job()])
        .github(api_factory(&github));
    build.pr_states = Some(old);
    let w = build.build();
    link_the_finished_job(&w).await;

    let list = w.call("lambert.list", json!({"flat": true})).await;

    assert!(error_code(&list).is_none(), "{list}");
    assert_eq!(
        requests_seen(&github).await,
        0,
        "list must not reach GitHub"
    );
    let task = list["nodes"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["node_id"] == "demo.task-b"))
        .unwrap_or_else(|| panic!("no task B row: {list}"));
    assert_ne!(task["status"], "done", "{task}");
    assert_eq!(
        task["not_done_because"], "merged; not known to be on main: not checked yet",
        "{task}"
    );
}
