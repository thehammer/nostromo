//! Lambert slice NS4: the daemon's background work.
//!
//! What `lambert_host::tasks::start` keeps going once the daemon is up: a status
//! sync every minute (a task whose job is queued or running becomes
//! `in-progress` in its own file), a pull-request refresher (first run 30 s
//! after start, then every 10 minutes, fetching only the stale open PRs), and
//! the failing of run records a previous daemon left `running`. A host that does
//! not serve the tree starts none of it.
//!
//! Time is tokio's paused clock: nothing here waits in real time. The engine's
//! clock is a test clock that moves with it, so PR staleness (ten minutes) can be
//! crossed without sleeping. Engine work runs on real blocking threads, so a test
//! polls for an effect (`eventually`) and gives "nothing happened" assertions a
//! short real-time `settle`; neither ever awaits a timer, so paused time only
//! moves when a test advances it.
//!
//! Fixtures: `tests/fixtures/lambert/host/` (a lambert root with the registered
//! PRD `demo` and two ready tasks, plus an engine state dir seeded with every
//! node `ready`, so one read that shows a job is a change that gets written).
//! Mother's jobs are built per test in a temp root, so a job can arrive *after*
//! the start-up warm-up. GitHub is a wiremock; nothing touches `~/.mother`,
//! `~/.nostromo` or the real network.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use lambert_core::clock::Clock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use lambert_core::runs::{RunRecord, RunStore};
use lambert_core::status::FrameRunState;
use nostromo::data::authored_prs::github::Api;
use nostromo::data::pr_states::PrStateCache;
use nostromo::lambert_host::tasks::start;
use nostromo::lambert_host::{ApiFactory, Availability, LambertHost};
use nostromo::mother::history::JobHistory;
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::MotherJob;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio::sync::watch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

// ═════════════════════════════════════════════════════════════════════════════
// Rig
// ═════════════════════════════════════════════════════════════════════════════

const NODE_TITLE: &str = "Zebra crossing rewrite";
const PR_TITLE_PREFIX: &str = "Secret PR title";

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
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

/// The engine's clock: moves only when the test moves it.
struct TestClock(Mutex<DateTime<Utc>>);

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

fn pr_url(number: u64) -> String {
    format!("https://github.com/acme/widgets/pull/{number}")
}

/// How the PR-state cache starts out for one linked PR.
#[derive(Clone, Copy)]
enum Seed {
    /// Never fetched: no cache entry at all.
    Unseen,
    /// Open, fetched years ago.
    OpenStale,
    /// Open, fetched at the start of the test.
    OpenFresh,
    /// Merged into the default branch: final, never refetched.
    Merged,
    /// Merged, written by a daemon that never asked where to.
    MergedUnchecked,
    /// Stored with this status word, last fetched at this time.
    Stored(&'static str, &'static str),
    /// Merged somewhere other than the default branch, last fetched then.
    NotLanded(&'static str),
}

struct Spec {
    availability: Availability,
    api: Option<ApiFactory>,
    /// PR number and how the cache knows it; all linked from `demo.task-b`.
    prs: Vec<(u64, Seed)>,
    /// Text in `demo.task-b`'s `prs:` that is not a pull request.
    notes: Vec<String>,
    /// Written over `pr-states.json` as it is, before the cache is opened.
    cache_bytes: Option<&'static [u8]>,
    /// The engine already remembers `demo.task-b` as `done`, as an upgraded
    /// daemon's `derived-status.json` does.
    remembers_done: bool,
}

impl Spec {
    fn available() -> Spec {
        Spec {
            availability: Availability::Available,
            api: None,
            prs: vec![],
            notes: vec![],
            cache_bytes: None,
            remembers_done: false,
        }
    }
}

struct Rig {
    tree: TempDir,
    mother: TempDir,
    prs_dir: TempDir,
    clock: Arc<TestClock>,
    host: Arc<LambertHost>,
    _live_tx: watch::Sender<Vec<MotherJob>>,
    live_rx: watch::Receiver<Vec<MotherJob>>,
}

impl Rig {
    fn new(spec: Spec) -> Rig {
        let tree = TempDir::new().unwrap();
        copy_tree(&host_fixture(), tree.path());
        let root = tree.path().join("root");
        let mother = TempDir::new().unwrap();
        fs::create_dir_all(mother.path().join("jobs")).unwrap();
        fs::create_dir_all(mother.path().join("events")).unwrap();
        let prs_dir = TempDir::new().unwrap();
        let base = Utc::now();

        // The node the PRs hang off gets a recognisable title and the links.
        let task_b = root.join(".claude/lambert/nodes/demo/demo.task-b.md");
        let text = fs::read_to_string(&task_b).unwrap();
        let links: Vec<String> = spec
            .prs
            .iter()
            .map(|(n, _)| format!("\"{}\"", pr_url(*n)))
            .chain(spec.notes.iter().map(|t| format!("\"{t}\"")))
            .collect();
        let mut linked = text.replacen("title: Task B\n", &format!("title: {NODE_TITLE}\n"), 1);
        if !links.is_empty() {
            linked = linked.replacen(
                "parent_id: demo\n",
                &format!("parent_id: demo\nprs: [{}]\n", links.join(", ")),
                1,
            );
        }
        fs::write(&task_b, linked).unwrap();

        let mut seeded = Map::new();
        for (n, seed) in &spec.prs {
            let (status, fetched) = match seed {
                Seed::Unseen => continue,
                Seed::OpenStale => ("open", "2020-01-01T00:00:00Z".to_owned()),
                Seed::OpenFresh => ("open", base.to_rfc3339()),
                Seed::Merged => ("merged", base.to_rfc3339()),
                Seed::MergedUnchecked => ("merged", "2020-01-01T00:00:00Z".to_owned()),
                Seed::Stored(status, at) => (*status, (*at).to_owned()),
                Seed::NotLanded(at) => ("merged", (*at).to_owned()),
            };
            let mut entry = json!({
                "url": pr_url(*n), "number": n, "repo": "acme/widgets",
                "title": format!("Cached title {n}"), "status": status,
                "merged_at": null, "updated_at": null, "fetched_at": fetched,
            });
            if matches!(seed, Seed::Merged) {
                entry["landed"] = json!("yes");
            }
            if matches!(seed, Seed::NotLanded(_)) {
                entry["landed"] = json!({"no": {"branch": "stack/part-1"}});
            }
            seeded.insert(pr_url(*n), entry);
        }
        if !seeded.is_empty() {
            fs::write(
                prs_dir.path().join("pr-states.json"),
                Value::Object(seeded).to_string(),
            )
            .unwrap();
        }

        if let Some(bytes) = spec.cache_bytes {
            fs::write(prs_dir.path().join("pr-states.json"), bytes).unwrap();
        }
        if spec.remembers_done {
            let file = tree.path().join("state/derived-status.json");
            let mut last: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            last["demo.task-b"] = json!("done");
            fs::write(&file, last.to_string()).unwrap();
        }

        let clock = Arc::new(TestClock(Mutex::new(base)));
        let host = open_host(
            tree.path(),
            mother.path(),
            prs_dir.path(),
            clock.clone(),
            spec.availability,
            spec.api,
        );
        let (live_tx, live_rx) = watch::channel(vec![]);
        Rig {
            tree,
            mother,
            prs_dir,
            clock,
            host,
            _live_tx: live_tx,
            live_rx,
        }
    }

    /// A new daemon over the same tree, Mother root and PR-state directory.
    fn restart(&mut self, api: Option<ApiFactory>) {
        self.host = open_host(
            self.tree.path(),
            self.mother.path(),
            self.prs_dir.path(),
            self.clock.clone(),
            Availability::Available,
            api,
        );
    }

    /// Starts the daemon's tasks and lets them begin their timers, so the
    /// intervals count from now (paused time has not moved).
    async fn start(&self) {
        start(Arc::clone(&self.host), self.live_rx.clone());
        settle().await;
    }

    fn task_file(&self, id: &str) -> PathBuf {
        self.tree
            .path()
            .join("root/.claude/lambert/nodes/demo")
            .join(format!("{id}.md"))
    }

    fn runs_dir(&self) -> PathBuf {
        self.tree.path().join("state/runs")
    }

    /// Mother now holds a job in `state` whose plan names `node`.
    fn add_job(&self, id: &str, state: &str, node: &str) {
        let record = json!({
            "id": id, "title": "A job", "repo": "demo", "state": state,
            "created_at": "2026-12-24T09:00:00Z", "started_at": null,
            "finished_at": null, "plan_path": format!("/tmp/plans/{id}.md"),
            "pr_url": null,
        });
        fs::write(
            self.mother.path().join("jobs").join(format!("{id}.json")),
            record.to_string(),
        )
        .unwrap();
        fs::write(
            self.mother
                .path()
                .join("events")
                .join(format!("{id}-plan.md")),
            format!("# A job\n\nNode: {node}\n\nDo the work.\n"),
        )
        .unwrap();
    }

    /// Moves paused time and the engine's clock together.
    async fn advance(&self, by: Duration) {
        *self.clock.0.lock().unwrap() += chrono::Duration::from_std(by).unwrap();
        tokio::time::advance(by).await;
    }

    /// Every file under the tree copy (root and engine state), by path.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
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
        walk(self.tree.path(), &mut out);
        out
    }

    fn cached_prs(&self) -> Value {
        fs::read(self.prs_dir.path().join("pr-states.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}))
    }
}

fn open_host(
    tree: &Path,
    mother: &Path,
    prs_dir: &Path,
    clock: Arc<TestClock>,
    availability: Availability,
    api: Option<ApiFactory>,
) -> Arc<LambertHost> {
    let engine = Engine::open(EngineConfig {
        root: tree.join("root"),
        state_dir: tree.join("state"),
        clock,
        settings: LambertSettings::default(),
    })
    .expect("the engine opens");
    Arc::new(LambertHost::new(
        engine,
        availability,
        JobHistory::new(mother),
        FingerprintCache::default(),
        None,
        PrStateCache::open(prs_dir),
        api,
        Arc::new(|| None),
    ))
}

/// Lets blocking work that is already under way finish, then returns without
/// moving paused time (it never awaits a timer).
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Polls `cond` until it holds. Never awaits a timer, so paused time stays put.
async fn eventually<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..1000 {
        if cond().await {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for: {what}");
}

/// The value of the file's front-matter `status:` line.
fn file_status(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("status: "))
        .unwrap_or_else(|| panic!("no status line in {}", path.display()))
        .trim()
        .to_string()
}

// ═════════════════════════════════════════════════════════════════════════════
// GitHub, as a wiremock
// ═════════════════════════════════════════════════════════════════════════════

/// The PR numbers one GraphQL state query asks about.
fn numbers_asked(request: &Request) -> Vec<u64> {
    let body: Value = request.body_json().expect("a JSON body");
    let query = body["query"].as_str().expect("a query");
    query
        .lines()
        .filter_map(|l| l.split("pullRequest(number: ").nth(1))
        .filter_map(|rest| rest.split(')').next()?.parse().ok())
        .collect()
}

/// Answers every PR asked about as open, with a recognisable title.
struct EveryPrOpen;

impl Respond for EveryPrOpen {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut data = Map::new();
        data.insert(
            "rateLimit".into(),
            json!({"cost": 1, "remaining": 4990, "limit": 5000, "resetAt": "2030-01-01T00:00:00Z"}),
        );
        for (i, n) in numbers_asked(request).into_iter().enumerate() {
            data.insert(
                format!("p{i}"),
                json!({"pullRequest": {
                    "number": n, "title": format!("{PR_TITLE_PREFIX} {n}"),
                    "state": "OPEN", "merged": false, "mergedAt": null,
                    "updatedAt": "2026-12-24T10:00:00Z", "url": pr_url(n),
                }}),
            );
        }
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

/// GitHub answering every state query, except that the first `fail_first`
/// requests get a 502.
async fn github(fail_first: u64) -> MockServer {
    let server = MockServer::start().await;
    if fail_first > 0 {
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(fail_first)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(EveryPrOpen)
        .with_priority(2)
        .mount(&server)
        .await;
    server
}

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

/// Per state query GitHub has seen, the PR numbers it asked about. The reads
/// of what a pull request holds (`lambert_pr_contents.rs`) are left out.
async fn asked(server: &MockServer) -> Vec<Vec<u64>> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .filter(|r| r.url.path() == "/graphql")
        .map(|r| {
            let mut n = numbers_asked(r);
            n.sort_unstable();
            n
        })
        .collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// Captured logs
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuf {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    fn warnings(&self) -> usize {
        self.text().lines().filter(|l| l.contains("WARN")).count()
    }
}

/// Captures what the test's own thread logs (the tasks run on it) until the
/// guard drops.
fn capture_logs() -> (LogBuf, tracing::subscriber::DefaultGuard) {
    // A test with no subscriber that reaches a log line first would otherwise
    // have that line cached as disabled for every thread.
    static EVERY_THREAD: std::sync::Once = std::sync::Once::new();
    EVERY_THREAD.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt().with_writer(io::sink).finish(),
        );
    });
    let buf = LogBuf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (buf, tracing::subscriber::set_default(subscriber))
}

// ═════════════════════════════════════════════════════════════════════════════
// NS4-1  the status sync
// ═════════════════════════════════════════════════════════════════════════════

/// A task whose job arrives after start-up stays `ready` until the first
/// 60-second tick, then reads `in-progress` in its own file.
async fn a_job_moves_its_task_on_the_first_sync_tick(job_state: &str) {
    let rig = Rig::new(Spec::available());
    rig.start().await;
    rig.add_job("job-new", job_state, "demo.task-a");
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "ready");

    rig.advance(Duration::from_secs(59)).await;
    settle().await;
    assert_eq!(
        file_status(&rig.task_file("demo.task-a")),
        "ready",
        "nothing is written before the first tick"
    );

    rig.advance(Duration::from_secs(2)).await;
    eventually("the task file reads in-progress", || async {
        file_status(&rig.task_file("demo.task-a")) == "in-progress"
    })
    .await;
    assert_eq!(
        file_status(&rig.task_file("demo.task-b")),
        "ready",
        "a task no job names is left alone"
    );
}

#[tokio::test(start_paused = true)]
async fn a_queued_job_moves_its_task_to_in_progress_on_the_first_sync_tick() {
    a_job_moves_its_task_on_the_first_sync_tick("queued").await;
}

#[tokio::test(start_paused = true)]
async fn a_running_job_moves_its_task_to_in_progress_on_the_first_sync_tick() {
    a_job_moves_its_task_on_the_first_sync_tick("running").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// NS4-2  the pull-request refresher
// ═════════════════════════════════════════════════════════════════════════════

/// PR 11 never fetched, 12 open and stale, 13 merged, 14 open and fresh.
fn four_prs(github: &MockServer) -> Spec {
    Spec {
        api: Some(api_factory(github)),
        prs: vec![
            (11, Seed::Unseen),
            (12, Seed::OpenStale),
            (13, Seed::Merged),
            (14, Seed::OpenFresh),
        ],
        ..Spec::available()
    }
}

#[tokio::test(start_paused = true)]
async fn the_refresher_first_runs_at_thirty_seconds_and_fetches_only_stale_open_prs() {
    let gh = github(0).await;
    let rig = Rig::new(four_prs(&gh));
    rig.start().await;

    rig.advance(Duration::from_secs(29)).await;
    settle().await;
    assert!(
        asked(&gh).await.is_empty(),
        "nothing is fetched before 30 s"
    );

    rig.advance(Duration::from_secs(1)).await;
    eventually("the first refresh", || async {
        !asked(&gh).await.is_empty()
    })
    .await;
    settle().await;
    assert_eq!(
        asked(&gh).await,
        vec![vec![11, 12]],
        "only the never-fetched and the stale open PR: not the merged one, not the fresh one"
    );
}

#[tokio::test(start_paused = true)]
async fn the_refresher_runs_again_every_ten_minutes_after_the_first_run() {
    // GitHub keeps failing, so the PRs stay stale and every run has something
    // to fetch: the requests mark the runs.
    let gh = github(u64::MAX).await;
    let rig = Rig::new(Spec {
        api: Some(api_factory(&gh)),
        prs: vec![(11, Seed::Unseen), (12, Seed::OpenStale)],
        ..Spec::available()
    });
    rig.start().await;
    let runs = || async { asked(&gh).await.len() };

    rig.advance(Duration::from_secs(29)).await;
    settle().await;
    assert_eq!(runs().await, 0, "not before 30 s");

    rig.advance(Duration::from_secs(1)).await;
    eventually("the run at 30 s", || async { runs().await == 1 }).await;

    rig.advance(Duration::from_secs(10 * 60 - 1)).await;
    settle().await;
    assert_eq!(runs().await, 1, "not before ten minutes later");

    rig.advance(Duration::from_secs(1)).await;
    eventually("the run at 10 min 30 s", || async { runs().await == 2 }).await;

    rig.advance(Duration::from_secs(10 * 60)).await;
    eventually("the run at 20 min 30 s", || async { runs().await == 3 }).await;
    settle().await;
    assert_eq!(runs().await, 3);
}

/// The refresher against a GitHub that fails its first answer with a 5xx,
/// with the logs captured; stopped at the end of the second interval.
struct FailingThenRecovering {
    rig: Rig,
    gh: MockServer,
    logs: LogBuf,
    warnings_after_failure: usize,
    requests_after_failure: usize,
    _guard: tracing::subscriber::DefaultGuard,
}

async fn a_refresh_that_fails_then_recovers() -> FailingThenRecovering {
    let (logs, guard) = capture_logs();
    let gh = github(1).await;
    let rig = Rig::new(Spec {
        api: Some(api_factory(&gh)),
        prs: vec![(11, Seed::Unseen), (12, Seed::OpenStale)],
        ..Spec::available()
    });
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the failing refresh", || async {
        !asked(&gh).await.is_empty()
    })
    .await;
    settle().await;
    let warnings_after_failure = logs.warnings();
    let requests_after_failure = asked(&gh).await.len();

    rig.advance(Duration::from_secs(9 * 60)).await;
    settle().await;
    rig.advance(Duration::from_secs(60)).await;
    eventually("the retry", || async { asked(&gh).await.len() >= 2 }).await;
    eventually("the states are cached", || async {
        rig.cached_prs()[pr_url(11)]["status"] == "open"
    })
    .await;
    FailingThenRecovering {
        rig,
        gh,
        logs,
        warnings_after_failure,
        requests_after_failure,
        _guard: guard,
    }
}

#[tokio::test(start_paused = true)]
async fn a_github_5xx_is_logged_as_a_warning_and_retried_at_the_next_interval() {
    let run = a_refresh_that_fails_then_recovers().await;

    assert_eq!(run.requests_after_failure, 1, "one attempt at 30 s");
    assert!(
        run.warnings_after_failure >= 1,
        "the failure is logged at warn:\n{}",
        run.logs.text()
    );
    assert_eq!(
        asked(&run.gh).await,
        vec![vec![11, 12], vec![11, 12]],
        "the same PRs are asked for again at the next interval, and no sooner"
    );
    let kept = run.rig.cached_prs();
    assert_eq!(kept[pr_url(12)]["status"], "open", "{kept}");
}

// ═════════════════════════════════════════════════════════════════════════════
// NS4-3  runs left over from a previous daemon
// ═════════════════════════════════════════════════════════════════════════════

fn run_record(id: &str, state: FrameRunState) -> RunRecord {
    let started = "2026-12-24T09:00:00Z".parse().unwrap();
    let mut r = RunRecord::new(id, "demo", "demo", started, "a previous daemon");
    r.state = state;
    r
}

#[tokio::test(start_paused = true)]
async fn a_run_left_running_by_a_previous_daemon_is_failed_as_daemon_restarted() {
    let rig = Rig::new(Spec::available());
    let store = RunStore::open(rig.runs_dir());
    store
        .save(&run_record("run-left", FrameRunState::Running))
        .unwrap();
    store
        .save(&run_record("run-done", FrameRunState::Applied))
        .unwrap();

    rig.start().await;

    let fresh = RunStore::open(rig.runs_dir());
    let left = fresh.load("run-left").unwrap().expect("the record is kept");
    assert_eq!(left.state, FrameRunState::Failed);
    assert_eq!(left.failure.as_deref(), Some("daemon_restarted"));
    assert!(left.finished_at.is_some(), "it is marked finished");
    let done = fresh.load("run-done").unwrap().unwrap();
    assert_eq!(
        done.state,
        FrameRunState::Applied,
        "a finished run is not touched"
    );
    assert_eq!(done.failure, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// NS4-4  a host that does not serve the tree starts nothing
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn a_host_that_does_not_serve_the_tree_runs_no_background_work() {
    let gh = github(0).await;
    let detail = "the plan tree lives on mac-studio.local";
    let rig = Rig::new(Spec {
        availability: Availability::NotOnThisHost {
            detail: detail.to_owned(),
        },
        ..four_prs(&gh)
    });
    // The same setup that makes an available host write and fetch.
    rig.add_job("job-new", "queued", "demo.task-a");
    let before = rig.snapshot();

    rig.start().await;
    for _ in 0..5 {
        rig.advance(Duration::from_secs(60)).await;
        settle().await;
    }

    assert_eq!(rig.snapshot(), before, "no file under the tree changed");
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "ready");
    assert!(asked(&gh).await.is_empty(), "GitHub was never contacted");
    assert_eq!(
        rig.host.check(),
        Err(json!({"error": "not_on_this_host", "detail": detail}))
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// NS4-5  logs carry counts and errors, never titles or urls
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn logs_across_a_failed_and_a_successful_refresh_name_no_pr_url_pr_title_or_node_title() {
    let run = a_refresh_that_fails_then_recovers().await;
    // The node it all hangs off was read on the sync ticks in between.
    assert_eq!(
        file_status(&run.rig.task_file("demo.task-b")),
        "ready",
        "the tree was readable throughout"
    );

    let logs = run.logs.text();

    assert!(logs.contains("WARN"), "the failure was logged:\n{logs}");
    assert!(logs.contains("INFO"), "the success was logged:\n{logs}");
    for secret in [
        "github.com",
        "acme/widgets",
        "/pull/",
        PR_TITLE_PREFIX,
        "Cached title",
        NODE_TITLE,
        "Demo widget line",
    ] {
        assert!(
            !logs.contains(secret),
            "{secret:?} leaked into the logs:\n{logs}"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the one-time check of merged PRs an older daemon never asked about
// ═════════════════════════════════════════════════════════════════════════════

/// Answers every PR asked about as merged into `base`, in a repository whose
/// default branch is `default`.
#[derive(Clone)]
struct EveryPrMerged {
    base: &'static str,
    default: &'static str,
}

const ON_MAIN: EveryPrMerged = EveryPrMerged {
    base: "main",
    default: "main",
};

impl Respond for EveryPrMerged {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut data = Map::new();
        for (i, n) in numbers_asked(request).into_iter().enumerate() {
            data.insert(
                format!("p{i}"),
                json!({"pullRequest": {
                    "number": n, "title": format!("{PR_TITLE_PREFIX} {n}"),
                    "state": "MERGED", "merged": true, "mergedAt": "2026-12-24T10:00:00Z",
                    "updatedAt": "2026-12-24T10:00:00Z", "url": pr_url(n),
                    "baseRefName": self.base,
                    "mergeCommit": {"oid": format!("{n:040x}")},
                    "repository": {"defaultBranchRef": {"name": self.default}},
                }}),
            );
        }
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

/// GitHub answering merged-on-main, except that after `good` requests it
/// answers the next `bad_times` with `bad`.
async fn github_failing_after(good: u64, bad: ResponseTemplate, bad_times: u64) -> MockServer {
    let server = MockServer::start().await;
    if good > 0 {
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ON_MAIN)
            .up_to_n_times(good)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(bad)
        .up_to_n_times(bad_times)
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ON_MAIN)
        .with_priority(3)
        .mount(&server)
        .await;
    server
}

fn linked(gh: &MockServer, count: u64, seed: Seed) -> Spec {
    Spec {
        api: Some(api_factory(gh)),
        prs: (1..=count).map(|n| (n, seed)).collect(),
        ..Spec::available()
    }
}

/// Every PR number GitHub has been asked about, in order, repeats included.
async fn all_asked(server: &MockServer) -> Vec<u64> {
    asked(server).await.into_iter().flatten().collect()
}

fn known_on_main(rig: &Rig) -> usize {
    rig.cached_prs()
        .as_object()
        .map_or(0, |m| m.values().filter(|s| s["landed"] == "yes").count())
}

fn distinct(numbers: &[u64]) -> usize {
    numbers
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

#[tokio::test(start_paused = true)]
async fn a_normal_run_fetches_at_most_fifty_prs() {
    let gh = github(0).await;
    let rig = Rig::new(linked(&gh, 70, Seed::OpenStale));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the first refresh", || async {
        all_asked(&gh).await.len() >= 50
    })
    .await;
    settle().await;

    assert_eq!(all_asked(&gh).await.len(), 50);
}

#[tokio::test(start_paused = true)]
async fn unchecked_merged_prs_are_all_checked_once_up_to_five_hundred_a_run() {
    let gh = github_failing_after(u64::MAX, ResponseTemplate::new(502), 1).await;
    let rig = Rig::new(linked(&gh, 520, Seed::MergedUnchecked));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("five hundred checked in the first run", || async {
        known_on_main(&rig) >= 500
    })
    .await;
    settle().await;
    assert_eq!(all_asked(&gh).await.len(), 500, "and no more in one run");

    rig.advance(Duration::from_secs(10 * 60)).await;
    eventually("the rest on the next run", || async {
        known_on_main(&rig) == 520
    })
    .await;
    rig.advance(Duration::from_secs(2 * 60 * 60)).await;
    settle().await;

    let asked = all_asked(&gh).await;
    assert_eq!(
        (asked.len(), distinct(&asked)),
        (520, 520),
        "each PR once; one known to be on main is never asked about again"
    );
}

/// 130 unchecked PRs and a GitHub whose fourth request gets `bad`: the run
/// goes past fifty, stops there keeping what it has, and the next one finishes.
async fn a_catch_up_stops_at_the_first_failure_and_carries_on_next_run(bad: ResponseTemplate) {
    let gh = github_failing_after(3, bad, 1).await;
    let rig = Rig::new(linked(&gh, 130, Seed::MergedUnchecked));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the request that fails", || async {
        asked(&gh).await.len() >= 4
    })
    .await;
    settle().await;
    let requests = asked(&gh).await;
    assert_eq!(requests.len(), 4, "nothing is asked after the failure");
    let answered: usize = requests[..3].iter().map(Vec::len).sum();
    assert_eq!(known_on_main(&rig), answered, "what was answered is kept");

    rig.advance(Duration::from_secs(10 * 60)).await;
    eventually("the next run finishes the job", || async {
        known_on_main(&rig) == 130
    })
    .await;
    settle().await;

    let asked = all_asked(&gh).await;
    assert_eq!(distinct(&asked), 130);
    assert_eq!(
        asked.len(),
        130 + requests[3].len(),
        "only the PRs of the failed request are asked about twice"
    );
}

#[tokio::test(start_paused = true)]
async fn a_catch_up_stops_at_the_first_github_error_and_carries_on_next_run() {
    a_catch_up_stops_at_the_first_failure_and_carries_on_next_run(ResponseTemplate::new(502)).await;
}

#[tokio::test(start_paused = true)]
async fn a_catch_up_stops_at_the_first_rate_limit_and_carries_on_next_run() {
    a_catch_up_stops_at_the_first_failure_and_carries_on_next_run(
        ResponseTemplate::new(200).set_body_json(json!({
            "errors": [{"type": "RATE_LIMITED", "message": "API rate limit exceeded"}],
            "data": null,
        })),
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn what_a_catch_up_has_fetched_is_on_disk_while_the_run_is_still_going() {
    // The fourth request hangs for as long as the test looks.
    let gh = github_failing_after(
        3,
        ResponseTemplate::new(502).set_delay(Duration::from_secs(30)),
        u64::MAX,
    )
    .await;
    let rig = Rig::new(linked(&gh, 130, Seed::MergedUnchecked));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the request that hangs", || async {
        asked(&gh).await.len() >= 4
    })
    .await;

    assert!(
        known_on_main(&rig) >= 50,
        "the first fifty are saved: {}",
        known_on_main(&rig)
    );
}

/// `demo.task-b` says `done` in its file, and a succeeded job ties that to
/// the first of its linked pull requests.
fn a_done_task(spec: Spec) -> (Rig, String) {
    let rig = Rig::new(spec);
    let task = rig.task_file("demo.task-b");
    let text = fs::read_to_string(&task).unwrap();
    fs::write(&task, text.replacen("status: ready", "status: done", 1)).unwrap();
    rig.add_job("job-done", "succeeded", "demo.task-b");
    let record = rig.mother.path().join("jobs/job-done.json");
    let mut job: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    job["pr_url"] = json!(pr_url(1));
    fs::write(&record, job.to_string()).unwrap();
    let before = fs::read_to_string(&task).unwrap();
    (rig, before)
}

/// The first check of the merged PRs fails, the next finds the work on main;
/// the done task's file must not move at any point.
async fn a_done_task_survives_the_check_of_its_old_prs(remembers_done: bool) {
    let gh = github_failing_after(0, ResponseTemplate::new(502), 1).await;
    let (rig, before) = a_done_task(Spec {
        remembers_done,
        ..linked(&gh, 3, Seed::MergedUnchecked)
    });
    let task = rig.task_file("demo.task-b");
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the failing check", || async {
        !asked(&gh).await.is_empty()
    })
    .await;
    settle().await;
    rig.advance(Duration::from_secs(60)).await;
    settle().await;
    assert_eq!(
        fs::read_to_string(&task).unwrap(),
        before,
        "not yet checked"
    );

    rig.advance(Duration::from_secs(9 * 60)).await;
    eventually("the check that answers", || async {
        known_on_main(&rig) == 3
    })
    .await;
    rig.advance(Duration::from_secs(60)).await;
    settle().await;

    assert_eq!(
        fs::read_to_string(&task).unwrap(),
        before,
        "checked and on main"
    );
}

/// An upgraded daemon: both the file and its memory of the task say `done`.
#[tokio::test(start_paused = true)]
async fn a_task_that_says_done_is_not_rewritten_while_its_old_prs_are_being_checked() {
    a_done_task_survives_the_check_of_its_old_prs(true).await;
}

/// The file alone says `done`: the daemon last computed `ready`.
#[tokio::test(start_paused = true)]
async fn a_task_marked_done_since_the_last_read_is_not_rewritten_while_its_prs_are_checked() {
    a_done_task_survives_the_check_of_its_old_prs(false).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// a pr-states.json that cannot be read
// ═════════════════════════════════════════════════════════════════════════════

/// A cache file cut off part-way through.
const CUT_OFF: &[u8] = br#"{"https://github.com/acme/widgets/pull/1": {"url": "https://git"#;

/// `count` linked PRs and a cache file that cannot be parsed.
fn damaged(gh: &MockServer, count: u64) -> Spec {
    Spec {
        cache_bytes: Some(CUT_OFF),
        remembers_done: true,
        ..linked(gh, count, Seed::Unseen)
    }
}

fn assert_rebuilding(rig: &Rig) {
    let answer = rig
        .host
        .check()
        .expect_err("tools refuse until the PR states are rebuilt");
    assert_eq!(answer["error"], "pr_states_not_available", "{answer}");
    assert_eq!(answer["detail"], "PR states not available yet", "{answer}");
}

/// Files in the PR-state directory, other than the cache itself, holding the
/// damaged bytes.
fn kept_aside(rig: &Rig) -> usize {
    fs::read_dir(rig.prs_dir.path())
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .filter(|e| e.file_name() != "pr-states.json")
        .filter(|e| fs::read(e.path()).unwrap() == CUT_OFF)
        .count()
}

fn remembered(rig: &Rig, id: &str) -> Value {
    let bytes = fs::read(rig.tree.path().join("state/derived-status.json")).unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()[id].clone()
}

#[tokio::test(start_paused = true)]
async fn a_damaged_pr_cache_writes_no_status_while_github_cannot_be_reached() {
    let gh = github(u64::MAX).await;
    let (rig, before) = a_done_task(damaged(&gh, 3));
    let task = rig.task_file("demo.task-b");

    rig.start().await;
    assert_eq!(
        fs::read_to_string(&task).unwrap(),
        before,
        "the warm-up wrote nothing"
    );
    assert_rebuilding(&rig);
    // Work that an ordinary sync tick would write down.
    rig.add_job("job-new", "queued", "demo.task-a");

    rig.advance(Duration::from_secs(30)).await;
    eventually("the refresh that fails", || async {
        !asked(&gh).await.is_empty()
    })
    .await;
    settle().await;
    for _ in 0..11 {
        rig.advance(Duration::from_secs(60)).await;
        settle().await;
    }

    assert_eq!(fs::read_to_string(&task).unwrap(), before);
    assert_eq!(file_status(&rig.task_file("demo.task-a")), "ready");
    assert_eq!(remembered(&rig, "demo.task-b"), "done");
    assert_rebuilding(&rig);
    assert!(kept_aside(&rig) >= 1, "the damaged file is kept, intact");
}

#[tokio::test(start_paused = true)]
async fn a_damaged_pr_cache_is_rebuilt_from_github_and_then_status_sync_resumes() {
    let gh = github_failing_after(0, ResponseTemplate::new(502), 1).await;
    let (mut rig, before) = a_done_task(Spec {
        notes: vec!["see the follow-up".to_owned()],
        ..damaged(&gh, 3)
    });
    let task = rig.task_file("demo.task-b");
    rig.start().await;
    assert_rebuilding(&rig);

    rig.advance(Duration::from_secs(30)).await;
    eventually("the refresh that fails", || async {
        !asked(&gh).await.is_empty()
    })
    .await;
    settle().await;
    assert_rebuilding(&rig);

    rig.advance(Duration::from_secs(10 * 60)).await;
    eventually("the host serves the tree again", || async {
        rig.host.check().is_ok()
    })
    .await;
    assert_eq!(known_on_main(&rig), 3);

    rig.add_job("job-new", "queued", "demo.task-a");
    rig.advance(Duration::from_secs(60)).await;
    eventually("status sync has resumed", || async {
        file_status(&rig.task_file("demo.task-a")) == "in-progress"
    })
    .await;
    assert_eq!(
        fs::read_to_string(&task).unwrap(),
        before,
        "done stayed done"
    );
    assert!(kept_aside(&rig) >= 1, "the damaged file is never deleted");

    rig.restart(None);
    assert_eq!(rig.host.check(), Ok(()), "the rebuild is not forgotten");
}

#[tokio::test(start_paused = true)]
async fn a_restart_before_the_rebuild_is_still_not_available_and_writes_nothing() {
    let gh = github(u64::MAX).await;
    let (mut rig, before) = a_done_task(damaged(&gh, 3));
    assert_rebuilding(&rig);

    rig.restart(Some(api_factory(&gh)));
    assert_rebuilding(&rig);

    rig.start().await;
    rig.advance(Duration::from_secs(60)).await;
    settle().await;
    assert_eq!(
        fs::read_to_string(rig.task_file("demo.task-b")).unwrap(),
        before
    );
    assert_rebuilding(&rig);
    assert!(kept_aside(&rig) >= 1);
}

#[tokio::test(start_paused = true)]
async fn a_rebuild_fetches_more_than_fifty_linked_prs_in_one_run() {
    let gh = github_failing_after(u64::MAX, ResponseTemplate::new(502), 1).await;
    let (rig, before) = a_done_task(damaged(&gh, 120));
    rig.start().await;
    assert_rebuilding(&rig);

    rig.advance(Duration::from_secs(30)).await;
    eventually("all 120 fetched in the first run", || async {
        known_on_main(&rig) == 120 && rig.host.check().is_ok()
    })
    .await;
    rig.advance(Duration::from_secs(60)).await;
    settle().await;

    assert_eq!(
        fs::read_to_string(rig.task_file("demo.task-b")).unwrap(),
        before
    );
}

#[tokio::test(start_paused = true)]
async fn a_rebuild_is_not_over_until_every_linked_pr_has_been_fetched() {
    let gh = github_failing_after(3, ResponseTemplate::new(502), 1).await;
    let (rig, before) = a_done_task(damaged(&gh, 130));
    rig.start().await;
    assert_rebuilding(&rig);

    rig.advance(Duration::from_secs(30)).await;
    eventually("the request that fails", || async {
        asked(&gh).await.len() >= 4
    })
    .await;
    settle().await;
    rig.advance(Duration::from_secs(60)).await;
    settle().await;
    assert_rebuilding(&rig);
    assert_eq!(
        fs::read_to_string(rig.task_file("demo.task-b")).unwrap(),
        before
    );

    rig.advance(Duration::from_secs(9 * 60)).await;
    eventually("the next run finishes the rebuild", || async {
        rig.host.check().is_ok()
    })
    .await;
    assert_eq!(known_on_main(&rig), 130);
}

#[tokio::test(start_paused = true)]
async fn a_damaged_pr_cache_with_nothing_linked_does_not_leave_the_host_unavailable() {
    let gh = github(0).await;
    let rig = Rig::new(damaged(&gh, 0));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the host serves the tree", || async {
        rig.host.check().is_ok()
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_host_with_no_pr_cache_yet_serves_the_tree_at_once() {
    let gh = github(0).await;
    let rig = Rig::new(linked(&gh, 3, Seed::Unseen));

    assert_eq!(rig.host.check(), Ok(()));
}

// ═════════════════════════════════════════════════════════════════════════════
// what gets the refresher's limited slots
// ═════════════════════════════════════════════════════════════════════════════

/// Sixty PRs whose URLs sort first, all due, plus `others`.
fn sixty_due_and(gh: &MockServer, due: Seed, others: &[(u64, Seed)]) -> Spec {
    let mut spec = linked(gh, 60, due);
    spec.prs.extend_from_slice(others);
    spec
}

async fn first_refresh_requests(rig: &Rig, gh: &MockServer) -> Vec<Vec<u64>> {
    rig.start().await;
    rig.advance(Duration::from_secs(30)).await;
    eventually("the first refresh", || async {
        all_asked(gh).await.len() >= 50
    })
    .await;
    settle().await;
    asked(gh).await
}

#[tokio::test(start_paused = true)]
async fn never_fetched_and_longest_waiting_open_prs_go_first_whatever_their_urls() {
    let gh = github(0).await;
    let rig = Rig::new(sixty_due_and(
        &gh,
        Seed::Stored("unknown", "2021-01-01T00:00:00Z"),
        &[
            (998, Seed::Stored("open", "2019-01-01T00:00:00Z")),
            (999, Seed::Unseen),
        ],
    ));

    let requests = first_refresh_requests(&rig, &gh).await;

    let first = &requests[0];
    assert!(first.contains(&999), "never fetched: {requests:?}");
    assert!(first.contains(&998), "fetched longest ago: {requests:?}");
}

#[tokio::test(start_paused = true)]
async fn the_longest_waiting_merged_elsewhere_pr_is_rechecked_first_whatever_its_url() {
    let gh = github(0).await;
    let rig = Rig::new(sixty_due_and(
        &gh,
        Seed::NotLanded("2021-01-01T00:00:00Z"),
        &[(999, Seed::NotLanded("2019-01-01T00:00:00Z"))],
    ));

    let requests = first_refresh_requests(&rig, &gh).await;

    assert!(requests[0].contains(&999), "{requests:?}");
}

#[tokio::test(start_paused = true)]
async fn text_in_prs_that_is_not_a_pull_request_takes_no_fetch_slot() {
    let gh = github(0).await;
    let rig = Rig::new(Spec {
        // Each sorts ahead of any URL.
        notes: (0..60).map(|n| format!("a follow-up {n:02}")).collect(),
        ..linked(&gh, 3, Seed::Unseen)
    });
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    settle().await;
    settle().await;

    assert_eq!(
        asked(&gh).await,
        vec![vec![1, 2, 3]],
        "the real PRs, in the first run"
    );
}

#[tokio::test(start_paused = true)]
async fn logs_of_compares_that_fail_name_no_url_title_or_branch() {
    let (logs, _guard) = capture_logs();
    let gh = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(EveryPrMerged {
            base: "secret-side-branch",
            default: "secret-trunk",
        })
        .mount(&gh)
        .await;
    // One compare fails, and the next is rate limited.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&gh)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "60"))
        .with_priority(2)
        .mount(&gh)
        .await;
    let rig = Rig::new(linked(&gh, 3, Seed::MergedUnchecked));
    rig.start().await;

    rig.advance(Duration::from_secs(30)).await;
    eventually("the compares", || async {
        gh.received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|r| r.method.as_str() == "GET")
            .count()
            >= 2
    })
    .await;
    settle().await;

    let logs = logs.text();
    assert!(logs.contains("WARN"), "the limit is logged:\n{logs}");
    for secret in [
        "github.com",
        "acme/widgets",
        "/pull/",
        "/compare/",
        "secret-side-branch",
        "secret-trunk",
        PR_TITLE_PREFIX,
        "Cached title",
        NODE_TITLE,
    ] {
        assert!(
            !logs.contains(secret),
            "{secret:?} leaked into the logs:\n{logs}"
        );
    }
}
