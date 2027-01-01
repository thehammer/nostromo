//! Lambert NF2: `lambert.frame` and `lambert.summarize_lineage` live, from the
//! outside.
//!
//! Every call goes through `nostromo::mcp::tools::dispatch`, the way a
//! connected agent reaches it, against a Lambert host over a temp copy of the
//! fixture trees (`tests/fixtures/lambert/host`, `tests/fixtures/lambert/
//! mother_root`). The host is given a real `ProcessRunner` pointed at a fake
//! `claude`: a `#!/bin/sh` script in a temp dir that records what it was given
//! and prints canned `--output-format json` results (one for a framing step,
//! one for a summary). Notices go to a fake `NoticePort`. Nothing here touches
//! `~/.mother`, `~/.nostromo`, the real process table, the network or a real
//! `claude`.
//!
//! What is pinned here:
//!
//! * NF2-2  `lambert.frame` answers `{ run_id, state: "running" }` at once
//!   while the CLI is still working; the run later ends `proposed` with the
//!   decomposition the CLI returned, and the session that asked gets exactly
//!   one `lambert-frame:` notice. A stored proposal applies through the same
//!   tool (`{ run_id, state: "applied" }`) without asking the CLI again.
//! * NF2-3  The CLI is started read-only and capped: `--tools Read,Grep,Glob`,
//!   `--strict-mcp-config`, the `[lambert]` model and step budget, in the
//!   lambert root, marked `NOSTROMO_LAMBERT_FRAMER=1`.
//! * NF2-4  A Mother worker may not frame (`not_permitted`), and no run record
//!   is left behind.
//! * NF2-5  With no `claude` CLI on the host both tools answer `not_supported`,
//!   after the availability and write-guard checks.
//! * NF2-6  `lambert.summarize_lineage` answers the CLI's prose for a node's
//!   lineage, records it as one event, and does not run the CLI again for the
//!   same range.
//!
//! Every test holds one process-wide gate for its whole life so that no test
//! forks while another is between writing its fake script and executing it
//! (the classic "text file busy" race, as in `lambert_runner.rs`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use lambert_core::clock::FixedClock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use lambert_core::events::schema::EventType;
use lambert_core::runs::RunRecord;
use lambert_core::status::FrameRunState;
use nostromo::approvals::guard::ProcessTable;
use nostromo::data::pr_states::PrStateCache;
use nostromo::env_access::broker::ProcessSource;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::session_manager::{NoticeDelivery, LAMBERT_FRAME_KEY_PREFIX};
use nostromo::ipc::SessionManager;
use nostromo::lambert_host::notifier::NoticePort;
use nostromo::lambert_host::runner::ProcessRunner;
use nostromo::lambert_host::{Availability, LambertHost};
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use nostromo::mother::history::JobHistory;
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::MotherJob;
use nostromo::terminal::offers::OfferCaller;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

// ═════════════════════════════════════════════════════════════════════════════
// Rig
// ═════════════════════════════════════════════════════════════════════════════

/// The session tag every call comes from (the pty the tool call arrives on).
const PTY: &str = "cody-lambert";

/// What the fake CLI prints as a summary's prose.
const PROSE: &str = "Earlier the team framed the demo line into two small tasks.";

/// The `[lambert]` settings the host is configured with: not the defaults, so a
/// test can tell they reached the CLI.
const MODEL: &str = "sonnet";
const STEP_BUDGET: f64 = 1.5;

/// The node every test frames: a goal that already has two tasks.
const GOAL: &str = "demo";

/// The children the fake CLI proposes for [`GOAL`].
const CHILDREN: [&str; 2] = ["demo.fresh", "demo.fresher"];

static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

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

// ── the fake `claude` ─────────────────────────────────────────────────────────

/// Every invocation starts by recording what it was given into `$REC`: its
/// argv (each argument after an `<<ARG>>` marker, since an argument may span
/// lines), its working directory and its environment.
const PROLOGUE: &str = r#"#!/bin/sh
REC='__REC__'
: > "$REC/argv"
for a in "$@"; do printf '<<ARG>>%s\n' "$a" >> "$REC/argv"; done
pwd -P > "$REC/pwd"
env > "$REC/env"
kind=summary
for a in "$@"; do [ "$a" = "--json-schema" ] && kind=step; done
"#;

/// Answers a framing step (an invocation given `--json-schema`) with
/// `$REC/step_canned` and a summary with `$REC/summary_canned`, and logs which
/// kind it answered, one line per invocation, to `$REC/invocations`.
const ANSWER_FAST: &str = r#"cat > "$REC/stdin"
echo "$kind" >> "$REC/invocations"
if [ "$kind" = step ]; then cat "$REC/step_canned"; else cat "$REC/summary_canned"; fi
"#;

/// Never answers in any time a test would wait: `exec`, so the process that
/// sleeps is the one the host started.
const ANSWER_SLOW: &str = "echo \"$kind\" >> \"$REC/invocations\"\nexec sleep 10\n";

/// What the CLI prints for a framing step that proposes two tasks under
/// [`GOAL`].
///
/// The framer schema wraps the assessment in `{"assessment": ...}` so that
/// `oneOf` is never at the top level of the JSON Schema (the API rejects it
/// there). The canned response must match that wrapper.
fn decomposition() -> Value {
    let task = |suffix: &str, touches: &str| {
        json!({
            "suffix": suffix,
            "title": format!("Task {suffix}"),
            "grain": "task",
            "body": format!("Body of {suffix}."),
            "approach": {
                "summary": "Do it in one pass.",
                "commits_to": ["one pass"],
                "touches": [touches],
                "interfaces": { "changes": [], "uses": [] },
                "estimated_lines": 40,
            },
            "done_when": "The work is done.",
        })
    };
    json!({
        "assessment": {
            "kind": "decompose",
            "children": [task("fresh", "src/fresh.rs"), task("fresher", "src/fresher.rs")],
        }
    })
}

/// `claude -p --output-format json --json-schema ...`: the answer is both the
/// `structured_output` and its text in `result`.
fn step_envelope(answer: &Value) -> String {
    json!({
        "type": "result",
        "is_error": false,
        "subtype": "success",
        "result": answer.to_string(),
        "structured_output": answer,
        "total_cost_usd": 0.02,
    })
    .to_string()
}

/// `claude -p --output-format json` without a schema: prose in `result`.
fn summary_envelope(prose: &str) -> String {
    json!({
        "type": "result",
        "is_error": false,
        "subtype": "success",
        "result": prose,
        "total_cost_usd": 0.03,
    })
    .to_string()
}

/// The run of a summary that spent its budget.
fn budget_spent_envelope() -> String {
    json!({
        "type": "result",
        "is_error": true,
        "subtype": "error_max_budget_usd",
        "total_cost_usd": 0.5,
    })
    .to_string()
}

/// A fake `claude` and the directory it records into.
struct FakeClaude {
    _dir: TempDir,
    exe: PathBuf,
    rec: PathBuf,
}

impl FakeClaude {
    fn new(answer: &str, summary_canned: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rec = dir.path().join("rec");
        fs::create_dir(&rec).unwrap();
        fs::write(rec.join("step_canned"), step_envelope(&decomposition())).unwrap();
        fs::write(rec.join("summary_canned"), summary_canned).unwrap();
        let exe = dir.path().join("claude");
        let script = format!(
            "{}{}",
            PROLOGUE.replace("__REC__", rec.to_str().unwrap()),
            answer
        );
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        FakeClaude {
            _dir: dir,
            exe,
            rec,
        }
    }

    fn runner(&self) -> ProcessRunner {
        ProcessRunner::with_executable(&self.exe)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.rec.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// The arguments of the latest invocation.
    fn argv(&self) -> Vec<String> {
        self.read("argv")
            .split("<<ARG>>")
            .skip(1)
            .map(|a| a.strip_suffix('\n').unwrap_or(a).to_string())
            .collect()
    }

    /// `step` or `summary`, one per invocation so far, oldest first.
    fn invocations(&self) -> Vec<String> {
        fs::read_to_string(self.rec.join("invocations"))
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn env_has(&self, line: &str) -> bool {
        self.read("env").lines().any(|l| l == line)
    }
}

// ── the fake notice port ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Delivered {
    tag: String,
    key: String,
}

#[derive(Default)]
struct FakePort {
    calls: Mutex<Vec<Delivered>>,
}

impl FakePort {
    fn calls(&self) -> Vec<Delivered> {
        self.calls.lock().unwrap().clone()
    }
}

impl NoticePort for FakePort {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        _merged: &str,
        _fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        self.calls.lock().unwrap().push(Delivered {
            tag: tag.into(),
            key: key.into(),
        });
        Ok(NoticeDelivery::Woke)
    }
}

// ── the world ─────────────────────────────────────────────────────────────────

/// What the host is given as its `claude` CLI.
enum Cli {
    /// The fake answers at once, per [`ANSWER_FAST`].
    Fast,
    /// The fake takes ten seconds per invocation.
    Slow,
    /// `with_claude(Err(..))`: there is no CLI on this host.
    Missing,
}

struct Build {
    cli: Cli,
    processes: ProcessSource,
    availability: Availability,
    summary_canned: String,
}

impl Build {
    /// An available host, an ordinary (human) caller at pid 300, and a CLI
    /// that answers at once.
    fn new() -> Build {
        Build {
            cli: Cli::Fast,
            processes: source_of(interactive()),
            availability: Availability::Available,
            summary_canned: summary_envelope(PROSE),
        }
    }

    fn slow(mut self) -> Build {
        self.cli = Cli::Slow;
        self
    }

    fn no_cli(mut self) -> Build {
        self.cli = Cli::Missing;
        self
    }

    fn worker(mut self) -> Build {
        self.processes = source_of(worker());
        self
    }

    fn unavailable(mut self) -> Build {
        self.availability = Availability::NotOnThisHost {
            detail: "the plan tree lives on elsewhere".into(),
        };
        self
    }

    fn summary_budget_spent(mut self) -> Build {
        self.summary_canned = budget_spent_envelope();
        self
    }

    async fn build(self) -> World {
        let gate = serial().await;
        let tree = TempDir::new().unwrap();
        copy_tree(&host_fixture(), tree.path());
        let root = tree.path().join("root");
        let mother = tree.path().join("mother");
        copy_tree(&mother_fixture(), &mother);
        let prs_dir = TempDir::new().unwrap();

        let engine = Engine::open(EngineConfig {
            root: root.clone(),
            state_dir: tree.path().join("state"),
            clock: Arc::new(FixedClock(
                Utc.with_ymd_and_hms(2026, 12, 23, 3, 0, 0).unwrap(),
            )),
            settings: LambertSettings {
                framer_model: MODEL.into(),
                framer_step_budget_usd: STEP_BUDGET,
                ..LambertSettings::default()
            },
        })
        .expect("the engine opens");
        let port = Arc::new(FakePort::default());
        let (fake, claude) = match self.cli {
            Cli::Fast => {
                let fake = FakeClaude::new(ANSWER_FAST, &self.summary_canned);
                let runner = Ok(fake.runner());
                (Some(fake), runner)
            }
            Cli::Slow => {
                let fake = FakeClaude::new(ANSWER_SLOW, &self.summary_canned);
                let runner = Ok(fake.runner());
                (Some(fake), runner)
            }
            Cli::Missing => (None, Err(anyhow::anyhow!("no claude CLI on this host"))),
        };
        let host = Arc::new(
            LambertHost::new(
                engine,
                self.availability,
                JobHistory::new(mother),
                FingerprintCache::default(),
                None,
                PrStateCache::open(prs_dir.path()),
                None,
                self.processes,
            )
            .with_claude(claude, port.clone()),
        );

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
        state.lambert = Some(Arc::clone(&host));
        state.caller = OfferCaller {
            conn: 7,
            pid: Some(300),
        };
        let (jobs_tx, jobs_rx) = watch::channel(Vec::<MotherJob>::new());
        state.mother_jobs_rx = jobs_rx;

        World {
            tree,
            _prs_dir: prs_dir,
            _sessions: sessions,
            _bcast: bcast,
            _jobs_tx: jobs_tx,
            state,
            host,
            port,
            fake,
            _gate: gate,
        }
    }
}

struct World {
    tree: TempDir,
    _prs_dir: TempDir,
    _sessions: TempDir,
    _bcast: broadcast::Receiver<nostromo::ipc::protocol::ServerMsg>,
    _jobs_tx: watch::Sender<Vec<MotherJob>>,
    state: McpSharedState,
    host: Arc<LambertHost>,
    port: Arc<FakePort>,
    fake: Option<FakeClaude>,
    _gate: tokio::sync::MutexGuard<'static, ()>,
}

impl World {
    fn root(&self) -> PathBuf {
        self.tree.path().join("root")
    }

    fn fake(&self) -> &FakeClaude {
        self.fake.as_ref().expect("this world has a fake claude")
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

    /// The first call, so the engine's own bookkeeping on first contact with
    /// the tree has happened before a run snapshots the files.
    async fn settle(&self) {
        assert_ok(&self.call("lambert.list", json!({})).await);
    }

    /// Start a run on [`GOAL`] and return its id, from the immediate answer.
    async fn start_frame(&self) -> String {
        let reply = self.call("lambert.frame", json!({ "node_id": GOAL })).await;
        assert_ok(&reply);
        assert_eq!(reply["state"], json!("running"), "{reply}");
        reply["run_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| panic!("no run_id in {reply}"))
            .to_string()
    }

    fn record(&self, run_id: &str) -> RunRecord {
        self.host
            .engine
            .runs()
            .load(run_id)
            .expect("the run store reads")
            .unwrap_or_else(|| panic!("no run record {run_id}"))
    }

    /// Wait for the run to leave `running`, and return its record.
    async fn finished(&self, run_id: &str) -> RunRecord {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let record = self.record(run_id);
            if record.state != FrameRunState::Running {
                return record;
            }
            assert!(
                Instant::now() < deadline,
                "run {run_id} is still running after 60 s"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Frame [`GOAL`] with the fast CLI and wait for the proposal.
    async fn frame_to_proposal(&self) -> (String, RunRecord) {
        self.settle().await;
        let run_id = self.start_frame().await;
        let record = self.finished(&run_id).await;
        assert_eq!(
            record.state,
            FrameRunState::Proposed,
            "{:?}",
            record.failure
        );
        (run_id, record)
    }

    /// Frame, wait, and apply the proposal; the children now exist and carry a
    /// lineage in the run's session.
    async fn frame_and_apply(&self) -> (String, RunRecord) {
        let (run_id, record) = self.frame_to_proposal().await;
        let applied = self
            .call("lambert.frame", json!({ "node_id": GOAL, "apply": run_id }))
            .await;
        assert_eq!(
            applied,
            json!({ "run_id": run_id, "state": "applied" }),
            "{applied}"
        );
        (run_id, record)
    }

    /// Every run record on this host.
    fn run_records(&self) -> Vec<RunRecord> {
        self.host.engine.runs().all().expect("the run store reads")
    }

    fn summary_events(&self, session_id: &str) -> Vec<Value> {
        self.host
            .engine
            .events()
            .read_session(session_id)
            .expect("the session reads")
            .into_iter()
            .filter(|e| e.event_type == EventType::LineageSummaryCreated)
            .map(|e| e.payload)
            .collect()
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

fn proposed_ids(record: &RunRecord) -> Vec<String> {
    record.proposal.as_ref().expect("a proposal")["summary"]["tree"]
        .as_array()
        .expect("the proposal lists its nodes")
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.canonicalize().unwrap() == b.canonicalize().unwrap()
}

/// The value after `flag` in `argv`.
fn value_of<'a>(argv: &'a [String], flag: &str) -> &'a str {
    let at = argv
        .iter()
        .position(|a| a == flag)
        .unwrap_or_else(|| panic!("no {flag} in {argv:?}"));
    argv.get(at + 1)
        .unwrap_or_else(|| panic!("{flag} has no value in {argv:?}"))
}

// ═════════════════════════════════════════════════════════════════════════════
// NF2-2  lambert.frame answers at once and the run ends proposed, with one notice
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn frame_answers_with_a_run_id_in_under_two_seconds_while_the_cli_is_still_working() {
    let world = Build::new().slow().build().await;
    world.settle().await;

    let started = Instant::now();
    let reply = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;
    let latency = started.elapsed();

    assert_ok(&reply);
    assert_eq!(reply["state"], json!("running"), "{reply}");
    let run_id = reply["run_id"].as_str().expect("a run id");
    assert!(!run_id.is_empty());
    assert!(
        latency < Duration::from_secs(2),
        "the reply waited {latency:?}: it must not wait for the run"
    );
    // The run is on record and still going: the CLI has ten seconds of work
    // left.
    assert_eq!(world.record(run_id).state, FrameRunState::Running);
    assert!(
        world.port.calls().is_empty(),
        "nothing has finished, so nobody is told: {:?}",
        world.port.calls()
    );
    // The test ends here. Dropping the runtime drops the run, and with it the
    // sleeping child.
}

#[tokio::test]
async fn a_framing_run_ends_proposed_with_the_children_the_cli_returned() {
    let world = Build::new().build().await;
    world.settle().await;

    let run_id = world.start_frame().await;
    let record = world.finished(&run_id).await;

    assert_eq!(
        record.state,
        FrameRunState::Proposed,
        "{:?}",
        record.failure
    );
    assert_eq!(record.node_id, GOAL);
    let ids = proposed_ids(&record);
    for child in CHILDREN {
        assert!(ids.iter().any(|id| id == child), "{child} not in {ids:?}");
    }
    assert_eq!(
        world.fake().invocations(),
        vec!["step"],
        "one framing step and nothing else"
    );
    // A proposal writes no node file until it is applied.
    for child in CHILDREN {
        let answer = world.call("lambert.get", json!({ "node_id": child })).await;
        assert_error(&answer, "not_found");
    }
}

#[tokio::test]
async fn the_session_that_started_the_run_gets_exactly_one_lambert_frame_notice() {
    let world = Build::new().build().await;
    world.settle().await;

    let run_id = world.start_frame().await;
    world.finished(&run_id).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while world.port.calls().is_empty() {
        assert!(Instant::now() < deadline, "no notice after the run ended");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Room for a duplicate to show itself.
    tokio::time::sleep(Duration::from_millis(250)).await;

    let calls = world.port.calls();
    assert_eq!(calls.len(), 1, "exactly one notice per run: {calls:?}");
    assert_eq!(calls[0].tag, PTY, "the notice goes to the asking session");
    assert!(
        calls[0].key.starts_with(LAMBERT_FRAME_KEY_PREFIX),
        "{:?}",
        calls[0].key
    );
    assert!(calls[0].key.contains(&run_id), "{:?}", calls[0].key);
}

#[tokio::test]
async fn a_stored_proposal_is_applied_through_the_tool_without_asking_the_cli_again() {
    let world = Build::new().build().await;
    let (run_id, _) = world.frame_to_proposal().await;
    assert_eq!(world.fake().invocations(), vec!["step"]);

    let applied = world
        .call("lambert.frame", json!({ "node_id": GOAL, "apply": run_id }))
        .await;

    assert_eq!(applied, json!({ "run_id": run_id, "state": "applied" }));
    assert_eq!(world.record(&run_id).state, FrameRunState::Applied);
    for child in CHILDREN {
        let node = world.call("lambert.get", json!({ "node_id": child })).await;
        assert_ok(&node);
    }
    assert_eq!(
        world.fake().invocations(),
        vec!["step"],
        "an apply never frames"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NF2-3  the CLI is read-only, capped, in the lambert root and marked
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_cli_is_started_read_only_with_the_configured_model_and_budget_in_the_lambert_root() {
    let world = Build::new().build().await;

    world.frame_to_proposal().await;

    let fake = world.fake();
    let argv = fake.argv();
    assert_eq!(
        value_of(&argv, "--tools"),
        "Read,Grep,Glob",
        "only the read-only file tools: {argv:?}"
    );
    assert!(
        argv.iter().any(|a| a == "--strict-mcp-config"),
        "no MCP server is loaded: {argv:?}"
    );
    assert_eq!(value_of(&argv, "--model"), MODEL, "{argv:?}");
    assert_eq!(
        value_of(&argv, "--max-budget-usd").parse::<f64>().unwrap(),
        STEP_BUDGET,
        "{argv:?}"
    );
    let cwd = PathBuf::from(fake.read("pwd").trim());
    assert!(
        same_dir(&cwd, &world.root()),
        "ran in {cwd:?}, wanted the lambert root {:?}",
        world.root()
    );
    assert!(
        fake.env_has("NOSTROMO_LAMBERT_FRAMER=1"),
        "the child is told it is a framer run"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NF2-4  a Mother worker may not frame
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_mother_worker_may_not_frame_and_no_run_is_recorded_and_no_cli_is_started() {
    let world = Build::new().worker().build().await;

    let answer = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "not_permitted");
    assert!(
        world.run_records().is_empty(),
        "a refused call leaves no run: {:?}",
        world
            .run_records()
            .iter()
            .map(|r| &r.run_id)
            .collect::<Vec<_>>()
    );
    assert!(
        world.fake().invocations().is_empty(),
        "the CLI was started for a refused call"
    );
    assert!(world.port.calls().is_empty());
}

#[tokio::test]
async fn a_mother_worker_may_not_apply_a_proposal_either() {
    let world = Build::new().worker().build().await;

    let answer = world
        .call(
            "lambert.frame",
            json!({ "node_id": GOAL, "apply": "any-run" }),
        )
        .await;

    assert_error(&answer, "not_permitted");
}

#[tokio::test]
async fn summarizing_a_lineage_is_not_a_write_so_a_worker_is_not_refused() {
    let world = Build::new().worker().build().await;

    // `demo` has no lineage: the answer is the summary's own refusal, not the
    // write guard's.
    let answer = world
        .call("lambert.summarize_lineage", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "no_lineage");
}

// ═════════════════════════════════════════════════════════════════════════════
// NF2-5  no CLI on the host: not_supported, after the other checks
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn with_no_claude_cli_frame_is_not_supported_and_records_no_run() {
    let world = Build::new().no_cli().build().await;

    let answer = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "not_supported");
    assert!(world.run_records().is_empty());
    assert!(world.port.calls().is_empty());
}

#[tokio::test]
async fn with_no_claude_cli_summarize_lineage_is_not_supported() {
    let world = Build::new().no_cli().build().await;

    let answer = world
        .call("lambert.summarize_lineage", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "not_supported");
}

#[tokio::test]
async fn with_no_claude_cli_the_other_tools_still_answer() {
    let world = Build::new().no_cli().build().await;

    let list = world.call("lambert.list", json!({})).await;

    assert_ok(&list);
}

#[tokio::test]
async fn with_no_claude_cli_a_worker_is_still_not_permitted_to_frame() {
    let world = Build::new().no_cli().worker().build().await;

    let answer = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "not_permitted");
}

#[tokio::test]
async fn with_no_claude_cli_an_unavailable_host_still_answers_not_on_this_host() {
    let world = Build::new().no_cli().unavailable().build().await;

    let frame = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;
    let summary = world
        .call("lambert.summarize_lineage", json!({ "node_id": GOAL }))
        .await;

    assert_error(&frame, "not_on_this_host");
    assert_error(&summary, "not_on_this_host");
}

#[tokio::test]
async fn an_unavailable_host_answers_not_on_this_host_even_with_a_working_cli() {
    let world = Build::new().unavailable().build().await;

    let frame = world
        .call("lambert.frame", json!({ "node_id": GOAL }))
        .await;
    let summary = world
        .call("lambert.summarize_lineage", json!({ "node_id": GOAL }))
        .await;

    assert_error(&frame, "not_on_this_host");
    assert_error(&summary, "not_on_this_host");
    assert!(world.fake().invocations().is_empty());
    assert!(world.run_records().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// NF2-6  lambert.summarize_lineage
// ═════════════════════════════════════════════════════════════════════════════

/// The id of the session the applied children's lineage lives in.
fn session_of(record: &RunRecord) -> String {
    record.session_id.clone().expect("a run has a session")
}

#[tokio::test]
async fn summarize_lineage_answers_the_cli_prose_for_the_nodes_lineage() {
    let world = Build::new().build().await;
    let (_, record) = world.frame_and_apply().await;
    let session = session_of(&record);

    let answer = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": CHILDREN[0] }),
        )
        .await;

    assert_ok(&answer);
    assert!(
        answer["summary_id"].as_str().is_some_and(|s| !s.is_empty()),
        "{answer}"
    );
    assert_eq!(answer["content"], json!(PROSE), "{answer}");
    assert_eq!(
        answer["covers_from"]["session_id"],
        json!(session),
        "{answer}"
    );
    assert_eq!(
        answer["covers_through"]["session_id"],
        json!(session),
        "{answer}"
    );
    assert!(answer["covers_from"]["event_index"].is_u64(), "{answer}");
    assert!(answer["covers_through"]["event_index"].is_u64(), "{answer}");
    assert!(answer["covers_epochs"].is_array(), "{answer}");
    assert_eq!(
        world.fake().invocations(),
        vec!["step", "summary"],
        "one summary run, after the framing step"
    );
}

#[tokio::test]
async fn summarizing_appends_one_lineage_summary_event_to_the_session() {
    let world = Build::new().build().await;
    let (_, record) = world.frame_and_apply().await;
    let session = session_of(&record);
    assert!(world.summary_events(&session).is_empty());

    let answer = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": CHILDREN[0] }),
        )
        .await;

    assert_ok(&answer);
    let events = world.summary_events(&session);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["summary_id"], answer["summary_id"]);
    assert_eq!(events[0]["content"], json!(PROSE));
}

#[tokio::test]
async fn a_second_summary_of_the_same_range_returns_the_first_and_does_not_start_the_cli() {
    let world = Build::new().build().await;
    let (_, record) = world.frame_and_apply().await;
    let session = session_of(&record);
    let first = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": CHILDREN[0] }),
        )
        .await;
    assert_ok(&first);
    let runs_after_first = world.fake().invocations();

    let second = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": CHILDREN[0] }),
        )
        .await;

    assert_eq!(second, first, "the existing summary is returned as it was");
    assert_eq!(
        world.fake().invocations(),
        runs_after_first,
        "the CLI was started again for a range already summarised"
    );
    assert_eq!(world.summary_events(&session).len(), 1, "no second event");
}

#[tokio::test]
async fn summarizing_a_node_that_does_not_exist_is_not_found() {
    let world = Build::new().build().await;

    let answer = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": "no-such-node" }),
        )
        .await;

    assert_error(&answer, "not_found");
    assert!(world.fake().invocations().is_empty());
}

#[tokio::test]
async fn summarizing_a_node_with_no_lineage_says_so_and_does_not_start_the_cli() {
    let world = Build::new().build().await;

    // The fixture's own nodes were written by hand: no session made them.
    let answer = world
        .call("lambert.summarize_lineage", json!({ "node_id": GOAL }))
        .await;

    assert_error(&answer, "no_lineage");
    assert!(world.fake().invocations().is_empty());
}

#[tokio::test]
async fn a_summary_that_spends_its_budget_is_budget_exhausted_and_records_nothing() {
    let world = Build::new().summary_budget_spent().build().await;
    let (_, record) = world.frame_and_apply().await;
    let session = session_of(&record);

    let answer = world
        .call(
            "lambert.summarize_lineage",
            json!({ "node_id": CHILDREN[0] }),
        )
        .await;

    assert_error(&answer, "budget_exhausted");
    assert!(world.summary_events(&session).is_empty());
}
