//! Fakes for Perri's run (`nostromo::perri_run`): a session host that records
//! what the runner asked of it and lets a test speak for the session, a
//! preflight whose answers a test sets, and a world that builds a real
//! `PerriRunner` over a real in-memory decision store.
//!
//! Shared by `tests/perri_run.rs`, `tests/mcp_perri_run.rs` and
//! `tests/perri_run_wire.rs`.

#![allow(dead_code, unused_imports)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use nostromo::data::perri_decisions::post::EngineConfig;
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    BatchLabel, Confidence, DecisionKind, DecisionPr, DecisionStore, Engine, FindingCounts,
    Recommendation, ReviewDraft, ReviewEvent,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::data::work::picks::transcript_dir_for;
use nostromo::ipc::session_manager::SessionRestrictions;
use nostromo::perri_run::{
    DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunFile, RunnerDeps,
    SessionSignal, StartedBy,
};
use tempfile::TempDir;
use tokio::sync::{mpsc, watch, Notify};

/// The decision store's host name.
pub const HOST: &str = "kobe";
pub const REPO: &str = "sample-org/sample-app";
/// A repo this Mac treats as PHI-protected (`phi_repos = ["admin-portal"]`).
pub const PHI_REPO: &str = "sample-org/admin-portal";

pub fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

/// Who starts runs in these tests.
pub fn by_mac() -> StartedBy {
    StartedBy::mac(HOST)
}

// ── the queue ────────────────────────────────────────────────────────────────

pub fn item_in(repo: &str, n: u64) -> PrQueueItem {
    PrQueueItem {
        repo: repo.into(),
        number: n,
        title: format!("Change {n}"),
        author: "dev-author".into(),
        url: format!("https://github.com/{repo}/pull/{n}"),
        bucket: "needs_review".into(),
        ci_state: CiState::Success,
        head_sha: sha('a'),
        changed_lines: Some(n % 50 + 1),
        ..Default::default()
    }
}

pub fn item(n: u64) -> PrQueueItem {
    item_in(REPO, n)
}

pub fn queue_of(items: Vec<PrQueueItem>) -> PrQueueSnapshot {
    PrQueueSnapshot {
        generated_at: Some(Utc::now()),
        items,
        ..Default::default()
    }
}

/// A queue of `REPO` PRs `1..=n`, in order.
pub fn queue_1_to(n: u64) -> PrQueueSnapshot {
    queue_of((1..=n).map(item).collect())
}

// ── decisions, recorded the way `perri.propose_decision` records them ────────

pub fn decision_pr(repo: &str, n: u64, head: &str) -> DecisionPr {
    DecisionPr {
        repo: repo.into(),
        number: n,
        head_sha: head.into(),
        title: format!("Change {n}"),
        author: "dev-author".into(),
        changed_lines: Some(10),
        ci: CiState::Success,
        protected: repo == PHI_REPO,
    }
}

fn draft(event: ReviewEvent, body: &str) -> ReviewDraft {
    ReviewDraft {
        event,
        body: body.into(),
        comments: vec![],
    }
}

/// A single-PR decision with `recommendation` on `repo#n` at `head`, its id.
pub fn propose_at(
    engine: &Engine,
    run_id: Option<&str>,
    recommendation: Recommendation,
    repo: &str,
    n: u64,
    head: &str,
) -> String {
    let draft = match recommendation {
        Recommendation::Approve => Some(draft(ReviewEvent::Approve, "Looks good.")),
        Recommendation::Comment => Some(draft(ReviewEvent::Approve, "One note, not blocking.")),
        Recommendation::RequestChanges => {
            Some(draft(ReviewEvent::RequestChanges, "Please add a backoff."))
        }
        _ => None,
    };
    engine
        .store()
        .propose(NewDecision {
            run_id: run_id.map(str::to_owned),
            kind: DecisionKind::Single,
            prs: vec![decision_pr(repo, n, head)],
            recommendation,
            confidence: Confidence::High,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            counts: FindingCounts::default(),
            reasoning: "Sample reasoning.".into(),
            reasoning_redacted: false,
            draft,
            batch_label: None,
        })
        .expect("recorded")
        .id
}

/// A single-PR decision on `REPO#n` at the queue's head.
pub fn propose(
    engine: &Engine,
    run_id: Option<&str>,
    recommendation: Recommendation,
    n: u64,
) -> String {
    propose_at(engine, run_id, recommendation, REPO, n, &sha('a'))
}

/// An approve batch of `REPO` PRs `members`, its id.
pub fn propose_batch(engine: &Engine, run_id: Option<&str>, members: &[u64]) -> String {
    engine
        .store()
        .propose(NewDecision {
            run_id: run_id.map(str::to_owned),
            kind: DecisionKind::Batch,
            prs: members
                .iter()
                .map(|n| decision_pr(REPO, *n, &sha('a')))
                .collect(),
            recommendation: Recommendation::Approve,
            confidence: Confidence::High,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            counts: FindingCounts::default(),
            reasoning: "Patch bumps with green CI.".into(),
            reasoning_redacted: false,
            draft: None,
            batch_label: Some(BatchLabel::DependencyBumps),
        })
        .expect("recorded")
        .id
}

// ── the fake session host ────────────────────────────────────────────────────

/// One `spawn` the runner asked for.
#[derive(Debug, Clone)]
pub struct Spawned {
    pub tag: String,
    pub agent: String,
    pub view: String,
    pub cwd: PathBuf,
    pub restrictions: SessionRestrictions,
}

#[derive(Default)]
struct Log {
    spawns: Vec<Spawned>,
    sends: Vec<(String, String)>,
    stops: Vec<String>,
}

/// Records what the runner asks; the test speaks for the session through
/// [`FakeHost::signal`]. Like `claude`, a spawned session writes into its
/// working directory and, when a projects directory is set, keeps a
/// transcript directory named for that working directory.
pub struct FakeHost {
    log: Mutex<Log>,
    tx: Mutex<Option<mpsc::UnboundedSender<SessionSignal>>>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<SessionSignal>>>,
    pub fail_spawn: AtomicBool,
    pub fail_send: AtomicBool,
    projects_dir: Option<PathBuf>,
}

impl FakeHost {
    pub fn new(projects_dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new(FakeHost {
            log: Mutex::new(Log::default()),
            tx: Mutex::new(None),
            rx: Mutex::new(None),
            fail_spawn: AtomicBool::new(false),
            fail_send: AtomicBool::new(false),
            projects_dir,
        })
    }

    pub fn spawns(&self) -> Vec<Spawned> {
        self.log.lock().unwrap().spawns.clone()
    }

    pub fn sends(&self) -> Vec<(String, String)> {
        self.log.lock().unwrap().sends.clone()
    }

    pub fn stops(&self) -> Vec<String> {
        self.log.lock().unwrap().stops.clone()
    }

    /// The working directory of the last spawn.
    pub fn last_cwd(&self) -> PathBuf {
        self.spawns()
            .last()
            .expect("a session was spawned")
            .cwd
            .clone()
    }

    /// The session reports `s` (ignored if nobody listens any more).
    pub fn signal(&self, s: SessionSignal) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(s);
        }
    }

    pub fn turn_ended(&self) {
        self.signal(SessionSignal::TurnEnded {
            error: false,
            cost_usd: 1.25,
            background: false,
        });
    }
}

impl PerriRunHost for FakeHost {
    fn spawn(
        &self,
        tag: &str,
        agent: &str,
        view: &str,
        cwd: &Path,
        restrictions: &SessionRestrictions,
    ) -> Result<(), String> {
        self.log.lock().unwrap().spawns.push(Spawned {
            tag: tag.into(),
            agent: agent.into(),
            view: view.into(),
            cwd: cwd.to_path_buf(),
            restrictions: restrictions.clone(),
        });
        if self.fail_spawn.load(Ordering::SeqCst) {
            return Err("claude is not installed".into());
        }
        // What a working session leaves behind.
        std::fs::create_dir_all(cwd.join("wt")).map_err(|e| e.to_string())?;
        std::fs::write(cwd.join("wt").join("notes.txt"), "third-party text")
            .map_err(|e| e.to_string())?;
        if let Some(projects) = &self.projects_dir {
            let t = transcript_dir_for(projects, cwd);
            std::fs::create_dir_all(&t).map_err(|e| e.to_string())?;
            std::fs::write(
                t.join("session.jsonl"),
                format!("{{\"cwd\":\"{}\"}}\n", cwd.display()),
            )
            .map_err(|e| e.to_string())?;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        *self.tx.lock().unwrap() = Some(tx);
        *self.rx.lock().unwrap() = Some(rx);
        Ok(())
    }

    fn signals(&self, _tag: &str) -> Option<mpsc::UnboundedReceiver<SessionSignal>> {
        self.rx.lock().unwrap().take()
    }

    fn send(&self, tag: &str, text: &str) -> Result<(), String> {
        self.log
            .lock()
            .unwrap()
            .sends
            .push((tag.into(), text.into()));
        if self.fail_send.load(Ordering::SeqCst) {
            return Err("the session did not take the message".into());
        }
        Ok(())
    }

    fn stop(&self, tag: &str) {
        self.log.lock().unwrap().stops.push(tag.into());
    }
}

// ── the fake preflight ───────────────────────────────────────────────────────

pub struct FakePreflight {
    pub enabled: AtomicBool,
    pub critical: AtomicBool,
    pub github_up: AtomicBool,
    /// How long `GET /user` takes.
    pub github_delay: Mutex<Duration>,
    /// When set, `GET /user` waits for this before answering.
    pub github_gate: Mutex<Option<Arc<Notify>>>,
}

impl Default for FakePreflight {
    fn default() -> Self {
        FakePreflight {
            enabled: AtomicBool::new(true),
            critical: AtomicBool::new(false),
            github_up: AtomicBool::new(true),
            github_delay: Mutex::new(Duration::ZERO),
            github_gate: Mutex::new(None),
        }
    }
}

#[async_trait]
impl Preflight for FakePreflight {
    fn perri_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn posture_critical(&self) -> bool {
        self.critical.load(Ordering::SeqCst)
    }

    async fn github_reachable(&self) -> bool {
        let gate = self.github_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let delay = *self.github_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.github_up.load(Ordering::SeqCst)
    }
}

// ── the world ────────────────────────────────────────────────────────────────

pub struct Setup {
    pub queue: PrQueueSnapshot,
    pub config: PerriRunConfig,
    /// Written to `perri-run.json` before the runner opens.
    pub seed_file: Option<RunFile>,
    /// Run with the world's temp dir (it holds `state`, `scratch` and
    /// `projects`, all created) just before the runner opens: what an earlier
    /// daemon left on disk.
    pub before_open: Option<BeforeOpen>,
}

/// What [`Setup::before_open`] runs on the world's temp dir.
pub type BeforeOpen = Box<dyn FnOnce(&Path)>;

impl Default for Setup {
    fn default() -> Self {
        Setup {
            queue: queue_1_to(3),
            config: PerriRunConfig::default(),
            seed_file: None,
            before_open: None,
        }
    }
}

/// A real runner over a real in-memory decision store, a fake host and a fake
/// preflight, with its state, scratch and projects directories in a temp dir.
pub struct World {
    pub runner: Arc<PerriRunner>,
    pub host: Arc<FakeHost>,
    pub preflight: Arc<FakePreflight>,
    pub engine: Arc<Engine>,
    pub queue: watch::Sender<Option<PrQueueSnapshot>>,
    pub queue_rx: watch::Receiver<Option<PrQueueSnapshot>>,
    pub denials: Arc<DenyCounter>,
    pub config: PerriRunConfig,
    pub dir: TempDir,
}

pub fn engine() -> Arc<Engine> {
    let store = Arc::new(DecisionStore::in_memory(HOST));
    let mut cfg = EngineConfig::new(
        "http://127.0.0.1:9".into(),
        Arc::new(|| None::<String>),
        None,
    );
    cfg.phi_repos = vec!["admin-portal".into()];
    Engine::new(store, cfg)
}

impl World {
    pub fn new(setup: Setup) -> World {
        Self::with_engine(setup, engine())
    }

    pub fn with_engine(mut setup: Setup, engine: Arc<Engine>) -> World {
        let dir = TempDir::new().unwrap();
        for d in ["state", "scratch", "projects"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        if let Some(file) = &setup.seed_file {
            file.save(&dir.path().join("state").join("perri-run.json"))
                .unwrap();
        }
        if let Some(before_open) = setup.before_open.take() {
            before_open(dir.path());
        }
        let (queue, queue_rx) = watch::channel(Some(setup.queue));
        let host = FakeHost::new(Some(dir.path().join("projects")));
        let preflight = Arc::new(FakePreflight::default());
        let denials = Arc::new(DenyCounter::default());
        let runner = PerriRunner::open(RunnerDeps {
            host: Arc::clone(&host) as Arc<dyn PerriRunHost>,
            preflight: Arc::clone(&preflight) as Arc<dyn Preflight>,
            engine: Arc::clone(&engine),
            queue: queue_rx.clone(),
            state_root: dir.path().join("state"),
            scratch_root: Some(dir.path().join("scratch")),
            projects_dir: Some(dir.path().join("projects")),
            config: setup.config.clone(),
            denials: Arc::clone(&denials),
        });
        World {
            runner,
            host,
            preflight,
            engine,
            queue,
            queue_rx,
            denials,
            config: setup.config,
            dir,
        }
    }

    /// A second runner over the same state, as a restarted daemon opens it,
    /// with its own host.
    pub fn reopen(&self) -> (Arc<PerriRunner>, Arc<FakeHost>) {
        let host = FakeHost::new(Some(self.projects_dir()));
        let runner = PerriRunner::open(RunnerDeps {
            host: Arc::clone(&host) as Arc<dyn PerriRunHost>,
            preflight: Arc::clone(&self.preflight) as Arc<dyn Preflight>,
            engine: Arc::clone(&self.engine),
            queue: self.queue_rx.clone(),
            state_root: self.state_root(),
            scratch_root: Some(self.scratch_root()),
            projects_dir: Some(self.projects_dir()),
            config: self.config.clone(),
            denials: Arc::new(DenyCounter::default()),
        });
        (runner, host)
    }

    pub fn state_root(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    pub fn scratch_root(&self) -> PathBuf {
        self.dir.path().join("scratch")
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.dir.path().join("projects")
    }

    pub fn file_path(&self) -> PathBuf {
        self.state_root().join("perri-run.json")
    }

    /// What `perri-run.json` holds now.
    pub fn file(&self) -> RunFile {
        RunFile::load(&self.file_path())
    }

    /// The entries of the scratch root.
    pub fn scratch_entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.scratch_root())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }

    /// The entries of the projects directory.
    pub fn projects_entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.projects_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }
}

/// Wait (up to about 5 s, of tokio time) until `cond` holds.
pub async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..500 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cond(), "timed out waiting for {what}");
}
