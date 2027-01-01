//! The auto-start runner, end to end (`docs/session-autostart.md`): a real
//! `SessionManager` starting fake `claude` children, paced by the runner on a
//! paused tokio clock, with the wall time the policy reads taken from a
//! `ManualClock` and the machine's memory from an injected reader.
//!
//! What is observed is what the daemon does: which sessions are alive, the
//! state frame the app is shown, what the fake `claude` saw (its arguments,
//! its folder, everything on its stdin), what the book file holds, and what the
//! runner logs. Nothing reads `~/.nostromo` or `~/.mother`: every store is a
//! tempdir.
//!
//! The fake `claude` (`NOSTROMO_CLAUDE_BIN`) records into its own folder:
//! `.argv` (its arguments, one a line), `.starts` (a line per start) and
//! `.stdin` (everything the daemon wrote to it). It stays alive until a
//! `.die` file appears in that folder, then exits. Because it writes where it
//! runs, a file in a focus's folder proves the child ran there.

use super::*;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use serde_json::Map;

use crate::ipc::protocol::{AutostartEntryState, AutostartHold};
use crate::ipc::session_autostart::{
    decide, AutostartConfig as Config, BookEntry, Decision, World, BOOK_FILE,
};
use crate::ipc::session_manager::SessionRestrictions;
use crate::mother::audit::MotherAudit;
use crate::mother::notices::{
    attach, ManualClock, NoticeConfig, NoticeEngine, NoticeReason, NoticeScope, NoticeStatus,
};
use crate::mother::origin::{JobAnnotation, NotifyLevel, OriginKind, OriginView};
use crate::mother::MotherJob;

/// 2026-10-20 12:00:00 UTC.
const T0: i64 = 1_792_497_600_000;

fn wall(after: Duration) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(T0 + after.as_millis() as i64).unwrap()
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn mins(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

// ── the fake claude ──────────────────────────────────────────────────────────

const FAKE_CLAUDE: &str = r#"#!/bin/sh
here=$(pwd -P)
printf '%s\n' "$@" > "$here/.argv"
printf 'START\n' >> "$here/.starts"
me=$$
( while [ ! -f "$here/.die" ] && kill -0 "$me" 2>/dev/null; do sleep 0.05; done; kill "$me" 2>/dev/null ) >/dev/null 2>&1 &
# fd 3 keeps the daemon's stdout pipe open for as long as cat runs.
exec cat 3>&1 >> "$here/.stdin"
"#;

/// `NOSTROMO_CLAUDE_BIN` is process-wide: tests that start sessions take the
/// lock every test that sets it takes (`session_manager::CLAUDE_BIN_ENV_LOCK`).
use crate::ipc::session_manager::CLAUDE_BIN_ENV_LOCK as CLAUDE_ENV;
static FAKE_DIR: OnceLock<PathBuf> = OnceLock::new();

fn fake_script() -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    FAKE_DIR
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!(
                "nostromo-autostart-fake-claude-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("fake claude dir");
            let script = dir.join("claude");
            std::fs::write(&script, FAKE_CLAUDE).expect("write fake claude");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake claude");
            dir
        })
        .join("claude")
}

struct ClaudeEnv(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl ClaudeEnv {
    fn point_at(bin: &Path) -> Self {
        let guard = CLAUDE_ENV.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var(crate::ipc::session_manager::CLAUDE_BIN_ENV, bin);
        Self(guard)
    }
}

impl Drop for ClaudeEnv {
    fn drop(&mut self) {
        std::env::remove_var(crate::ipc::session_manager::CLAUDE_BIN_ENV);
    }
}

// ── the rig ──────────────────────────────────────────────────────────────────

fn validator() -> Validator {
    Validator {
        agent_exists: Arc::new(|name| name == "cody"),
    }
}

struct Spec<'a> {
    tags: &'a [&'a str],
    opted_out: &'a [&'a str],
    max: u32,
    stagger_secs: u32,
    /// `NOSTROMO_CLAUDE_BIN` names a file that does not exist.
    broken_claude: bool,
    /// A real notice engine is attached to the manager and the runner.
    with_engine: bool,
    /// Folder name per tag, when the default is not wanted.
    folder_of: Option<fn(&str) -> String>,
    /// A name per tag for the book's `view_name`.
    view_of: Option<fn(&str) -> String>,
    /// The periodic sweep runs. Off unless a test is about it: the older
    /// tests count starts a notice or a floor caused, which the sweep would
    /// also cause.
    sweep: bool,
}

impl Default for Spec<'_> {
    fn default() -> Self {
        Self {
            tags: &[],
            opted_out: &[],
            max: 30,
            stagger_secs: 3,
            broken_claude: false,
            with_engine: false,
            folder_of: None,
            view_of: None,
            sweep: false,
        }
    }
}

struct Rig {
    // Declared first, dropped last: the env var stays set while children die.
    _env: ClaudeEnv,
    dir: tempfile::TempDir,
    tags: Vec<String>,
    folders: HashMap<String, PathBuf>,
    mgr: Arc<Mutex<SessionManager>>,
    handle: Arc<AutostartHandle>,
    clock: ManualClock,
    memory: Arc<Mutex<MemorySignal>>,
    memory_reads: Arc<AtomicUsize>,
    engine: Option<Arc<NoticeEngine>>,
    book_path: PathBuf,
    cfg: Config,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // The test runtime waits for the children's reader threads, which end
        // when the children do.
        self.mgr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown_with_grace(Duration::from_millis(500));
    }
}

impl Rig {
    fn build(spec: Spec<'_>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let bin = if spec.broken_claude {
            dir.path().join("SECRET-ERR-1").join("claude")
        } else {
            fake_script()
        };
        let env = ClaudeEnv::point_at(&bin);

        // One real folder per focus, and the daemon's id store naming the
        // session each one resumes.
        let mut folders = HashMap::new();
        let mut store = serde_json::Map::new();
        let mut registry = Vec::new();
        for tag in spec.tags {
            let name = spec
                .folder_of
                .map_or_else(|| format!("work-{tag}"), |f| f(tag));
            let folder = dir.path().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let folder = folder.canonicalize().unwrap();
            store.insert((*tag).into(), serde_json::json!(format!("sid-{tag}")));
            registry.push(BookEntry {
                tag: (*tag).into(),
                agent_name: "cody".into(),
                view_name: spec
                    .view_of
                    .map_or_else(|| format!("View {tag}"), |f| f(tag)),
                cwd: folder.to_string_lossy().into_owned(),
                no_codebase: false,
                keep_running: !spec.opted_out.contains(tag),
                extra: Map::new(),
            });
            folders.insert((*tag).to_owned(), folder);
        }
        let book_path = dir.path().join("nostromo").join(BOOK_FILE);
        Book {
            registry,
            ..Book::default()
        }
        .save(&book_path)
        .unwrap();

        let store_path = dir.path().join("sessions.json");
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            store_path.clone(),
        )));
        std::fs::write(&store_path, serde_json::to_vec(&store).unwrap()).unwrap();

        let cfg = Config {
            max: spec.max,
            stagger_secs: spec.stagger_secs,
        };
        let (handle, input) = AutostartHandle::new(book_path.clone(), validator(), cfg);
        {
            let mut m = mgr.lock().unwrap();
            m.set_lifecycle_hook(handle.lifecycle_hook());
            m.configure_autostart(Arc::clone(&handle));
        }

        let clock = ManualClock::new(T0);
        let engine = spec.with_engine.then(|| {
            let engine = NoticeEngine::new(NoticeConfig {
                store_path: None,
                audit: MotherAudit::open(&dir.path().join("audit").join("mother.jsonl")).unwrap(),
                clock: Arc::new(clock.clone()),
                pr_routing: false,
                review_wake: false,
                calendar_lead_minutes: None,
                subscriptions: false,
                peer_messages: false,
            });
            attach(&engine, &mgr);
            engine.set_not_running_hook(handle.not_running_hook());
            engine
        });

        let memory = Arc::new(Mutex::new(MemorySignal::Normal));
        let memory_reads = Arc::new(AtomicUsize::new(0));
        let reader: MemoryReader = {
            let (memory, reads) = (Arc::clone(&memory), Arc::clone(&memory_reads));
            Arc::new(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                *memory.lock().unwrap()
            })
        };
        spawn_runner_with_sweep(
            &handle,
            input,
            &mgr,
            Arc::new(clock.clone()),
            reader,
            spec.sweep.then_some(SWEEP_EVERY),
        );

        Rig {
            _env: env,
            dir,
            tags: spec.tags.iter().map(|t| (*t).to_owned()).collect(),
            folders,
            mgr,
            handle,
            clock,
            memory,
            memory_reads,
            engine,
            book_path,
            cfg,
        }
    }

    fn new(tags: &[&str]) -> Rig {
        Self::build(Spec {
            tags,
            ..Spec::default()
        })
    }

    fn folder(&self, tag: &str) -> &Path {
        &self.folders[tag]
    }

    // ── time ──

    /// Let the runner do everything that is due now.
    async fn settle(&self) {
        for _ in 0..30 {
            tokio::task::yield_now().await;
        }
    }

    /// Move the wall clock and the paused tokio clock together, in steps small
    /// enough that the runner's pacing (one start a stagger, a read every 15 s)
    /// is what it would be in real time.
    async fn advance(&self, d: Duration) {
        let step = if d > secs(60) { secs(5) } else { secs(1) };
        let mut left = d;
        while left > Duration::ZERO {
            let s = left.min(step);
            self.clock.advance(s.as_millis() as i64);
            tokio::time::advance(s).await;
            self.settle().await;
            left -= s;
        }
    }

    /// Advance the paused clock a second at a time, giving the real session
    /// processes a moment of real time between steps, until exactly `tags` are
    /// live. A start is a real process spawn: a fixed number of virtual seconds
    /// races it on a loaded machine.
    async fn advance_until_live(&self, tags: &[&str]) {
        for _ in 0..600 {
            self.advance(secs(1)).await;
            if self.live_tags() == tags {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(self.live_tags(), tags, "the sessions never all came up");
    }

    /// Wait (real time) for `probe`, giving the runner its turns meanwhile.
    async fn eventually(&self, what: &str, mut probe: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + secs(30);
        loop {
            tokio::task::yield_now().await;
            if probe() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // ── what is alive, what the app is shown ──

    fn live(&self, tag: &str) -> bool {
        self.mgr.lock().unwrap().has_live_session(tag)
    }

    /// The live sessions, in the book's order.
    fn live_tags(&self) -> Vec<String> {
        self.tags.iter().filter(|t| self.live(t)).cloned().collect()
    }

    fn entry(&self, tag: &str) -> AutostartEntryState {
        match self.handle.state_msg() {
            ServerMsg::SessionAutostartState { entries, .. } => entries
                .into_iter()
                .find(|e| e.tag == tag)
                .unwrap_or_else(|| panic!("{tag} is not in the state frame")),
            other => panic!("not a state frame: {other:?}"),
        }
    }

    fn outcome(&self, tag: &str) -> Option<AutostartOutcome> {
        self.entry(tag).last_outcome
    }

    fn waiting(&self) -> Option<AutostartWaiting> {
        match self.handle.state_msg() {
            ServerMsg::SessionAutostartState { waiting, .. } => waiting,
            other => panic!("not a state frame: {other:?}"),
        }
    }

    // ── what the fake claude saw ──

    fn starts(&self, tag: &str) -> usize {
        std::fs::read_to_string(self.folder(tag).join(".starts"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn argv(&self, tag: &str) -> Vec<String> {
        std::fs::read_to_string(self.folder(tag).join(".argv"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn stdin(&self, tag: &str) -> String {
        std::fs::read_to_string(self.folder(tag).join(".stdin")).unwrap_or_default()
    }

    async fn wait_for_start(&self, tag: &str, n: usize) {
        self.eventually(&format!("{tag} start #{n}"), || self.starts(tag) >= n)
            .await;
    }

    // ── driving it ──

    async fn notice(&self, tag: &str) {
        self.handle.notice(tag);
        self.settle().await;
    }

    fn make_children_exit(&self, tag: &str) {
        std::fs::write(self.folder(tag).join(".die"), "").unwrap();
    }

    fn let_children_live(&self, tag: &str) {
        let _ = std::fs::remove_file(self.folder(tag).join(".die"));
    }

    /// The session of `tag` (told to exit) is gone ten seconds after it
    /// started, and the daemon's supervisor notices.
    async fn crash(&self, tag: &str) {
        self.eventually(&format!("{tag} to exit"), || !self.live(tag))
            .await;
        self.advance(secs(10)).await;
        self.mgr.lock().unwrap().reap_and_recover();
        self.settle().await;
    }

    /// A start the way the Mac app does it.
    fn open_in_app(&self, tag: &str) {
        let r = self.mgr.lock().unwrap().spawn_session_requested(
            tag.to_owned(),
            "cody".into(),
            format!("View {tag}"),
            Some(self.folder(tag).to_path_buf()),
            None,
            false,
            false,
        );
        r.expect("the app's start");
    }

    fn push_registry(&self, tags: &[&str]) {
        let metas: Vec<FocusMeta> = tags
            .iter()
            .map(|t| focus(t, "cody", Some(self.folder(t))))
            .collect();
        let (_, departed) = self.mgr.lock().unwrap().set_focus_registry(metas.clone());
        self.handle.on_registry_push(true, &metas, &departed);
    }
}

fn focus(tag: &str, agent: &str, cwd: Option<&Path>) -> FocusMeta {
    FocusMeta {
        tag: tag.into(),
        display_name: format!("Name {tag}"),
        agent_name: agent.into(),
        project_name: None,
        org: None,
        is_built_in: false,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
        keep_running: None,
        started_from: None,
    }
}

fn job(tag: &str, id: &str) -> MotherJob {
    MotherJob {
        id: id.to_owned(),
        state: "succeeded".to_owned(),
        title: format!("Job {id}"),
        nostromo: Some(JobAnnotation {
            origin: OriginView {
                kind: OriginKind::Focus,
                focus_tag: Some(tag.to_owned()),
                ..Default::default()
            },
            notify: None,
            notice: None,
            ..Default::default()
        }),
        ..Default::default()
    }
}

impl Rig {
    /// The job notice for `tag` is due now: the engine hands it over.
    fn notify(&self, jobs: &[MotherJob]) {
        let engine = self.engine.as_ref().expect("a rig with an engine");
        engine.on_jobs(jobs);
        self.clock.advance(30_000);
        engine.tick();
    }

    fn engine(&self) -> &Arc<NoticeEngine> {
        self.engine.as_ref().expect("a rig with an engine")
    }

    fn notice_status(&self, job: &str) -> (NoticeStatus, Option<NoticeReason>) {
        let n = self
            .engine()
            .notice_of(job)
            .expect("the engine knows the job");
        (n.status, n.reason)
    }

    fn set_mode(&self, tag: &str, mode: NotifyLevel) {
        self.engine()
            .apply_settings(NoticeScope::Focus, Some(tag), Some(mode), None)
            .expect("a valid setting");
    }
}

/// How many notice elements were written to `tag`'s stdin.
fn told(stdin: &str) -> usize {
    stdin.matches("nostromo-mother-job").count()
}

// ── 1. boot with the app closed ─────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn boot_with_the_app_closed_starts_every_eligible_focus_three_seconds_apart() {
    let rig = Rig::new(&["mike", "alpha", "zulu"]);

    rig.handle.boot();
    rig.settle().await;
    assert_eq!(
        rig.live_tags(),
        ["mike"],
        "the first at once, in book order"
    );

    rig.advance(secs(2)).await;
    assert_eq!(
        rig.live_tags(),
        ["mike"],
        "the next waits its three seconds"
    );
    rig.advance(secs(1)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha"]);

    rig.advance(secs(2)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha"]);
    rig.advance(secs(1)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha", "zulu"]);

    for tag in ["mike", "alpha", "zulu"] {
        let e = rig.entry(tag);
        assert_eq!(e.last_outcome, Some(AutostartOutcome::Started), "{tag}");
        assert_eq!(e.last_trigger, Some(AutostartTrigger::Boot), "{tag}");
        assert_eq!(e.failures, 0, "{tag}");
    }
    assert_eq!(rig.waiting(), None, "nothing is left waiting");
}

#[tokio::test(start_paused = true)]
async fn a_boot_start_resumes_the_stored_session_in_the_focus_folder_and_writes_nothing_to_it() {
    let rig = Rig::new(&["mike", "alpha"]);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(3)).await;

    for tag in ["mike", "alpha"] {
        // The fake wrote into the folder it ran in: it ran where the focus is.
        rig.wait_for_start(tag, 1).await;
        let argv = rig.argv(tag);
        let sid = format!("sid-{tag}");
        assert!(
            argv.windows(2).any(|w| w[0] == "--resume" && w[1] == sid),
            "{tag} resumes its stored session: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == "--session-id"),
            "{tag} does not start a new conversation: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|w| w[0] == "--agent" && w[1] == "cody")
                || argv.iter().any(|a| a == "cody"),
            "{tag} runs as its agent: {argv:?}"
        );
    }

    // No model call may happen until something is delivered: the child's stdin
    // stays empty. (A short real wait: there is no event to wait for.)
    std::thread::sleep(Duration::from_millis(300));
    for tag in ["mike", "alpha"] {
        assert_eq!(rig.stdin(tag), "", "{tag} was written to");
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_starts_before_the_daemon_is_told_to_boot() {
    let rig = Rig::new(&["mike", "alpha"]);
    rig.advance(secs(30)).await;
    assert!(rig.live_tags().is_empty());
    assert_eq!(rig.outcome("mike"), None);
}

#[tokio::test(start_paused = true)]
async fn a_focus_opted_out_is_not_started_at_boot() {
    let rig = Rig::build(Spec {
        tags: &["mike", "quiet", "zulu"],
        opted_out: &["quiet"],
        ..Spec::default()
    });

    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(10)).await;

    assert_eq!(rig.live_tags(), ["mike", "zulu"]);
    let e = rig.entry("quiet");
    assert!(!e.eligible);
    assert_eq!(e.last_outcome, None, "it was not even attempted");
    assert_eq!(rig.starts("quiet"), 0);
}

// ── 2. boot before the MCP bridge is ready ──────────────────────────────────

/// The runner's `session autostart` lines, with the quotes `tracing` puts
/// round string values taken off.
fn autostart_lines(log: &crate::test_log::Logged) -> Vec<String> {
    log.text()
        .lines()
        .filter(|l| l.contains("session_autostart:") && l.contains("session autostart"))
        .map(|l| l.replace('"', ""))
        .collect()
}

/// Everything this thread logs, with the target, so a runner line is told
/// from the manager's.
fn capture() -> (crate::test_log::Logged, tracing::subscriber::DefaultGuard) {
    crate::test_log::install_global_capture();
    let logged = crate::test_log::Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_target(true)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    (logged, tracing::subscriber::set_default(subscriber))
}

#[tokio::test(start_paused = true)]
async fn a_boot_before_the_mcp_bridge_is_ready_defers_without_counting_a_failure() {
    let (log, _guard) = capture();
    let rig = Rig::new(&["mike", "alpha"]);
    rig.mgr.lock().unwrap().await_mcp_bridge();

    rig.handle.boot();
    rig.settle().await;

    assert!(rig.live_tags().is_empty());
    for tag in ["mike", "alpha"] {
        let e = rig.entry(tag);
        assert_eq!(
            e.last_outcome,
            Some(AutostartOutcome::DeferredNotReady),
            "{tag}"
        );
        assert_eq!(e.failures, 0, "{tag}: nothing is counted against the focus");
        assert_eq!(e.held, None);
        assert_eq!(e.next_attempt_after, None, "no floor either");
    }
    assert_eq!(
        rig.waiting(),
        Some(AutostartWaiting {
            count: 2,
            reason: AutostartWaitReason::NotReady
        })
    );
    assert_eq!(autostart_lines(&log).len(), 2, "one attempt each");

    // Tried again after three seconds, not before.
    rig.advance(secs(2)).await;
    assert_eq!(autostart_lines(&log).len(), 2);
    rig.advance(secs(1)).await;
    assert_eq!(autostart_lines(&log).len(), 4, "each tried again");
    for tag in ["mike", "alpha"] {
        assert_eq!(rig.entry(tag).failures, 0, "{tag}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_sessions_start_once_the_mcp_bridge_is_ready() {
    let rig = Rig::new(&["mike", "alpha"]);
    rig.mgr.lock().unwrap().await_mcp_bridge();
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(3)).await;
    assert!(rig.live_tags().is_empty(), "the bridge is not ready");

    rig.mgr.lock().unwrap().mcp_bridge_unavailable();
    rig.advance(secs(3)).await;
    assert_eq!(
        rig.live_tags(),
        ["mike"],
        "the retry finds the daemon ready"
    );
    assert_eq!(rig.outcome("mike"), Some(AutostartOutcome::Started));
    assert_eq!(rig.entry("mike").failures, 0);

    rig.advance(secs(3)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha"], "staggered as ever");
}

// ── 3. the memory guard ─────────────────────────────────────────────────────

fn set_memory(rig: &Rig, signal: MemorySignal) {
    *rig.memory.lock().unwrap() = signal;
}

#[tokio::test(start_paused = true)]
async fn under_memory_pressure_nothing_starts_and_the_app_is_shown_why() {
    let rig = Rig::new(&["mike", "alpha", "zulu"]);
    set_memory(&rig, MemorySignal::Elevated);

    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(20)).await;

    assert!(rig.live_tags().is_empty());
    assert_eq!(
        rig.waiting(),
        Some(AutostartWaiting {
            count: 3,
            reason: AutostartWaitReason::LowMemory
        })
    );
}

#[tokio::test(start_paused = true)]
async fn memory_is_read_again_every_fifteen_seconds_not_more_often() {
    let rig = Rig::new(&["mike", "alpha", "zulu"]);
    set_memory(&rig, MemorySignal::Elevated);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(60)).await;

    let reads = rig.memory_reads.load(Ordering::SeqCst);
    assert!(
        (4..=6).contains(&reads),
        "one read at the start and one every 15 s for a minute: {reads}"
    );
}

#[tokio::test(start_paused = true)]
async fn starts_resume_staggered_once_memory_has_been_normal_for_thirty_seconds() {
    let rig = Rig::new(&["mike", "alpha", "zulu"]);
    set_memory(&rig, MemorySignal::Elevated);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(20)).await;
    assert!(rig.live_tags().is_empty());

    set_memory(&rig, MemorySignal::Normal);
    rig.advance(secs(29)).await;
    assert!(
        rig.live_tags().is_empty(),
        "normal for under 30 s is not enough"
    );

    // The runner reads every 15 s (at 30, 45, 60 s here), so the 30 s of calm
    // are confirmed by the read at 60 s.
    rig.advance(secs(11)).await;
    assert_eq!(rig.live_tags(), ["mike"], "the first is started");
    assert_eq!(
        rig.waiting(),
        Some(AutostartWaiting {
            count: 2,
            reason: AutostartWaitReason::Staggering
        })
    );

    rig.advance(secs(2)).await;
    assert_eq!(rig.live_tags(), ["mike"]);
    rig.advance(secs(1)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha"], "three seconds apart");
    rig.advance(secs(3)).await;
    assert_eq!(rig.live_tags(), ["mike", "alpha", "zulu"]);
}

#[tokio::test(start_paused = true)]
async fn a_dip_back_into_pressure_starts_the_thirty_seconds_over() {
    let rig = Rig::new(&["mike"]);
    set_memory(&rig, MemorySignal::Elevated);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(5)).await;

    // Normal at the next read (t=15), then pressured again before 30 s of calm.
    set_memory(&rig, MemorySignal::Normal);
    rig.advance(secs(20)).await; // t=25
    set_memory(&rig, MemorySignal::Elevated);
    rig.advance(secs(15)).await; // t=40: the read at 30 saw it
    set_memory(&rig, MemorySignal::Normal);

    // Without the dip the calm would have been confirmed by t=45.
    rig.advance(secs(10)).await; // t=50
    assert!(
        rig.live_tags().is_empty(),
        "the calm period started over at the dip"
    );
    rig.advance(secs(40)).await; // t=90
    assert_eq!(rig.live_tags(), ["mike"], "it resumes once calm again");
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_memory_signal_is_treated_as_normal() {
    let rig = Rig::new(&["mike"]);
    set_memory(&rig, MemorySignal::Unknown);
    rig.handle.boot();
    rig.settle().await;
    assert_eq!(rig.live_tags(), ["mike"]);
}

// ── 4. the cap ──────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn thirty_five_eligible_with_a_cap_of_thirty_start_thirty_and_five_hit_the_limit() {
    let tags: Vec<String> = (1..=35).map(|i| format!("f{i:02}")).collect();
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let rig = Rig::build(Spec {
        tags: &refs,
        max: 30,
        stagger_secs: 1,
        ..Spec::default()
    });

    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(40)).await;

    let live = rig.live_tags();
    assert_eq!(live.len(), 30);
    assert_eq!(live, tags[..30], "the first thirty in book order");
    for tag in &tags[..30] {
        assert_eq!(rig.outcome(tag), Some(AutostartOutcome::Started), "{tag}");
    }
    for tag in &tags[30..] {
        assert_eq!(rig.outcome(tag), Some(AutostartOutcome::Limit), "{tag}");
        assert!(!rig.live(tag));
    }
}

#[tokio::test(start_paused = true)]
async fn the_five_refused_for_the_limit_wait_as_limit_and_start_in_order_as_sessions_end() {
    let tags: Vec<String> = (1..=35).map(|i| format!("f{i:02}")).collect();
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let rig = Rig::build(Spec {
        tags: &refs,
        max: 30,
        stagger_secs: 1,
        ..Spec::default()
    });
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(40)).await;
    rig.advance(secs(70)).await; // all thirty past the settle minute

    assert_eq!(rig.live_tags().len(), 30);
    assert_eq!(
        rig.waiting(),
        Some(AutostartWaiting {
            count: 5,
            reason: AutostartWaitReason::Limit
        }),
        "queued, and the app is shown why"
    );

    // A session ends: the first of the five takes the slot, the rest wait.
    rig.make_children_exit("f01");
    rig.eventually("f01 to exit", || !rig.live("f01")).await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;
    rig.advance(secs(5)).await;
    assert!(rig.live("f31"), "the first waiting focus started");
    assert!(!rig.live("f32"));
    assert_eq!(
        rig.waiting().map(|w| (w.count, w.reason)),
        Some((4, AutostartWaitReason::Limit))
    );

    // The next to end frees the next in line.
    rig.make_children_exit("f02");
    rig.eventually("f02 to exit", || !rig.live("f02")).await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;
    rig.advance(secs(5)).await;
    assert!(rig.live("f32"), "in order");
    assert!(!rig.live("f33"));
}

// ── 5. the floor, the backoff and the crash hold ────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_focus_that_exits_soon_after_its_start_is_not_restarted_before_five_minutes() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;
    rig.crash("flaky").await;

    let e = rig.entry("flaky");
    assert_eq!(e.failures, 1, "an exit within a minute is a failure");
    assert_eq!(e.last_outcome, Some(AutostartOutcome::Failed));
    assert_eq!(e.last_started_at, Some(wall(Duration::ZERO)));
    assert_eq!(e.next_attempt_after, Some(wall(mins(5))));

    // A notice inside the floor starts nothing.
    rig.notice("flaky").await;
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::Floor));
    assert_eq!(
        rig.entry("flaky").last_trigger,
        Some(AutostartTrigger::Notice)
    );
    assert_eq!(rig.starts("flaky"), 1);

    rig.advance(mins(5) - secs(10) - secs(1)).await;
    rig.notice("flaky").await;
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::Floor));
    assert_eq!(rig.starts("flaky"), 1, "a second short of five minutes");

    rig.advance(secs(1)).await;
    rig.notice("flaky").await;
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::Started));
    rig.wait_for_start("flaky", 2).await;
    assert_eq!(rig.starts("flaky"), 2, "five minutes after the start");
}

#[tokio::test(start_paused = true)]
async fn a_restart_one_minute_after_a_clean_start_starts_the_focus() {
    let rig = Rig::new(&["steady"]);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(90)).await; // settled: a clean start
    assert_eq!(rig.entry("steady").failures, 0);
    assert_eq!(rig.entry("steady").next_attempt_after, None);

    // The daemon restarts: a new boot, the focus has no session.
    rig.make_children_exit("steady");
    rig.eventually("steady to exit", || !rig.live("steady"))
        .await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.let_children_live("steady");
    rig.settle().await;
    rig.handle.boot();
    rig.settle().await;
    rig.wait_for_start("steady", 2).await;
    assert!(rig.live("steady"), "no floor after a clean start");
}

#[tokio::test(start_paused = true)]
async fn a_focus_that_hit_the_floor_is_queued_and_starts_when_the_floor_ends() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;
    rig.crash("flaky").await;
    rig.let_children_live("flaky");

    // Asked inside the floor: no start now, and no further ask is needed.
    rig.notice("flaky").await;
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::Floor));
    assert_eq!(rig.starts("flaky"), 1);
    assert_eq!(rig.waiting().map(|w| w.count), Some(1), "kept, not dropped");

    rig.advance(mins(5)).await;
    rig.wait_for_start("flaky", 2).await;
    assert_eq!(rig.starts("flaky"), 2, "started when the floor ended");
}

#[tokio::test(start_paused = true)]
async fn the_wait_grows_after_each_failure_and_the_third_holds_the_focus_as_a_crash_loop() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;

    // First failure: five minutes after the start at t=0.
    rig.crash("flaky").await;
    rig.advance(mins(5) - secs(10)).await;
    rig.notice("flaky").await;
    rig.wait_for_start("flaky", 2).await;
    assert_eq!(rig.starts("flaky"), 2);

    // Second failure: ten minutes after the start at t=5 min.
    rig.crash("flaky").await;
    let e = rig.entry("flaky");
    assert_eq!(e.failures, 2);
    assert_eq!(e.next_attempt_after, Some(wall(mins(5) + mins(10))));
    rig.advance(mins(10) - secs(10) - secs(1)).await;
    rig.notice("flaky").await;
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::Floor));
    assert_eq!(rig.starts("flaky"), 2, "ten minutes, not five");
    rig.advance(secs(1)).await;
    rig.notice("flaky").await;
    rig.wait_for_start("flaky", 3).await;
    assert_eq!(rig.starts("flaky"), 3);

    // The third failure holds it.
    rig.crash("flaky").await;
    let e = rig.entry("flaky");
    assert_eq!(e.failures, 3);
    assert_eq!(e.held, Some(AutostartHold::CrashLoop));
    assert_eq!(e.last_outcome, Some(AutostartOutcome::CrashLoop));

    // No notice, however many and however late, starts a held focus.
    rig.advance(mins(60)).await;
    for _ in 0..20 {
        rig.handle.notice("flaky");
    }
    rig.handle.boot();
    rig.settle().await;
    assert_eq!(rig.starts("flaky"), 3, "held: never started again");
    assert!(!rig.live("flaky"));
    assert_eq!(rig.outcome("flaky"), Some(AutostartOutcome::CrashLoop));
}

#[tokio::test(start_paused = true)]
async fn the_crash_hold_survives_a_daemon_restart() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;
    rig.crash("flaky").await;
    rig.advance(mins(5)).await;
    rig.notice("flaky").await;
    rig.crash("flaky").await;
    rig.advance(mins(10)).await;
    rig.notice("flaky").await;
    rig.crash("flaky").await;
    assert_eq!(rig.entry("flaky").held, Some(AutostartHold::CrashLoop));

    // The daemon restarts: a new handle on the same file.
    let (reloaded, _input) = AutostartHandle::new(rig.book_path.clone(), validator(), rig.cfg);

    let book = reloaded.book();
    assert_eq!(
        book.state["flaky"].held,
        Some(AutostartHold::CrashLoop),
        "kept on disk"
    );
    match reloaded.state_msg() {
        ServerMsg::SessionAutostartState { entries, .. } => {
            assert_eq!(entries[0].held, Some(AutostartHold::CrashLoop));
            assert_eq!(entries[0].failures, 3);
        }
        other => panic!("{other:?}"),
    }
    let world = World {
        now: wall(mins(24 * 60)),
        alive_autostarted: 0,
        max: 30,
        registry_known: false,
        in_registry: false,
        live: false,
        user_stopped: false,
        memory: MemorySignal::Normal,
    };
    assert_eq!(decide(&book, "flaky", &world), Decision::CrashLoop);
}

#[tokio::test(start_paused = true)]
async fn the_operator_opening_a_held_focus_clears_the_hold_the_failures_and_the_floor() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;
    rig.crash("flaky").await;
    rig.advance(mins(5)).await;
    rig.notice("flaky").await;
    rig.crash("flaky").await;
    rig.advance(mins(10)).await;
    rig.notice("flaky").await;
    rig.crash("flaky").await;
    assert_eq!(rig.entry("flaky").held, Some(AutostartHold::CrashLoop));

    rig.let_children_live("flaky");
    rig.open_in_app("flaky");
    rig.settle().await;

    let e = rig.entry("flaky");
    assert_eq!(e.held, None);
    assert_eq!(e.failures, 0);
    assert_eq!(e.next_attempt_after, None, "no floor either");

    // And the daemon may keep it running again: it dies, a notice restarts it
    // at once (no floor, no hold).
    rig.make_children_exit("flaky");
    rig.crash("flaky").await;
    let starts = rig.starts("flaky");
    rig.notice("flaky").await;
    rig.wait_for_start("flaky", starts + 1).await;
}

#[tokio::test(start_paused = true)]
async fn a_session_that_lived_past_a_minute_did_not_fail() {
    let rig = Rig::new(&["steady"]);
    rig.handle.boot();
    rig.settle().await;

    rig.advance(secs(90)).await;
    rig.make_children_exit("steady");
    rig.eventually("steady to exit", || !rig.live("steady"))
        .await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;

    let e = rig.entry("steady");
    assert_eq!(e.failures, 0);
    assert_eq!(e.held, None);
}

#[tokio::test(start_paused = true)]
async fn a_session_that_lives_past_a_minute_ends_the_run_of_failures() {
    let rig = Rig::new(&["flaky"]);
    rig.make_children_exit("flaky");
    rig.handle.boot();
    rig.settle().await;

    rig.crash("flaky").await; // failure 1
    rig.advance(mins(5) - secs(10)).await;
    rig.notice("flaky").await;
    rig.crash("flaky").await; // failure 2
    rig.advance(mins(10) - secs(10)).await;
    rig.let_children_live("flaky");
    rig.notice("flaky").await;
    rig.wait_for_start("flaky", 3).await;
    rig.advance(secs(61)).await; // it lives: the run is over
    rig.make_children_exit("flaky");
    rig.eventually("flaky to exit", || !rig.live("flaky")).await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;
    assert_eq!(rig.entry("flaky").failures, 2, "its exit is no failure");

    // A failure now is the first of a new run, not the third.
    rig.advance(mins(5)).await;
    rig.notice("flaky").await;
    rig.wait_for_start("flaky", 4).await;
    rig.crash("flaky").await;
    let e = rig.entry("flaky");
    assert_eq!(e.failures, 3);
    assert_eq!(e.held, None, "not held: one failure in a row");
    assert_eq!(e.last_outcome, Some(AutostartOutcome::Failed));
}

// ── 11. notices cannot make a storm of starts ───────────────────────────────

#[tokio::test(start_paused = true)]
async fn twenty_notices_for_an_exited_focus_start_it_at_most_once_per_floor() {
    let rig = Rig::new(&["steady"]);
    rig.handle.boot();
    rig.settle().await;
    rig.make_children_exit("steady");
    rig.crash("steady").await;
    rig.let_children_live("steady");
    assert_eq!(rig.starts("steady"), 1);

    // Inside the floor.
    for _ in 0..20 {
        rig.handle.notice("steady");
    }
    rig.settle().await;
    assert_eq!(rig.starts("steady"), 1, "the floor holds");
    assert!(!rig.live("steady"));

    // Past it: one start, then the session is up and the rest find it so.
    rig.advance(mins(5)).await;
    for _ in 0..20 {
        rig.handle.notice("steady");
    }
    rig.settle().await;
    assert!(rig.live("steady"));
    rig.wait_for_start("steady", 2).await;
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.starts("steady"), 2, "one start for twenty notices");
}

#[tokio::test(start_paused = true)]
async fn a_notice_for_a_focus_that_already_has_a_session_starts_nothing() {
    let rig = Rig::new(&["steady"]);
    rig.handle.boot();
    rig.settle().await;
    rig.advance(mins(10)).await;
    for _ in 0..5 {
        rig.handle.notice("steady");
    }
    rig.settle().await;
    assert_eq!(rig.starts("steady"), 1);
    assert_eq!(
        rig.outcome("steady"),
        Some(AutostartOutcome::AlreadyRunning)
    );
}

#[tokio::test(start_paused = true)]
async fn a_notice_for_a_focus_the_book_does_not_know_starts_nothing() {
    let rig = Rig::new(&["steady"]);
    rig.notice("stranger").await;
    rig.notice("").await;
    assert!(rig.live_tags().is_empty());
    assert_eq!(rig.outcome("steady"), None);
}

// ── 6. what the book is written from ────────────────────────────────────────

/// A handle over a book path in a fresh tempdir with real folders for `tags`.
struct Bare {
    dir: tempfile::TempDir,
    path: PathBuf,
    handle: Arc<AutostartHandle>,
}

impl Bare {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nostromo").join(BOOK_FILE);
        let (handle, _input) = AutostartHandle::new(path.clone(), validator(), Config::default());
        Bare { dir, path, handle }
    }

    fn folder(&self, name: &str) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn on_disk(&self) -> Book {
        Book::load(&self.path, &validator())
    }

    fn tags_on_disk(&self) -> Vec<String> {
        self.on_disk().registry.into_iter().map(|e| e.tag).collect()
    }
}

#[test]
fn a_schema_2_push_from_the_verified_app_is_kept_in_the_book_file() {
    let b = Bare::new();
    let (a, c, q) = (b.folder("a"), b.folder("c"), b.folder("q"));
    let mut no_code = focus("nc", "cody", Some(&c));
    no_code.no_codebase = Some(true);
    let mut quiet = focus("quiet", "cody", Some(&q));
    quiet.keep_running = Some(false);

    b.handle.on_registry_push(
        true,
        &[focus("proj", "cody", Some(&a)), no_code, quiet],
        &[],
    );

    let book = b.on_disk();
    let tags: Vec<&str> = book.registry.iter().map(|e| e.tag.as_str()).collect();
    assert_eq!(tags, ["proj", "nc", "quiet"]);
    assert_eq!(book.entry("proj").unwrap().cwd, a.to_string_lossy());
    assert!(book.entry("nc").unwrap().no_codebase);
    assert!(!book.entry("quiet").unwrap().keep_running);
    assert!(book.entry("proj").unwrap().keep_running);
    assert_eq!(b.handle.book(), book, "memory and disk agree");
}

#[cfg(unix)]
#[test]
fn the_book_file_the_daemon_writes_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt as _;
    let b = Bare::new();
    let a = b.folder("a");
    b.handle
        .on_registry_push(true, &[focus("proj", "cody", Some(&a))], &[]);
    let mode = std::fs::metadata(&b.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_push_that_is_not_the_verified_apps_schema_2_list_never_changes_the_book_file() {
    // The same push as above, as every other kind of sender makes it
    // (`from_app_v2 == false`: another local process, or no `schema: 2`).
    let b = Bare::new();
    let a = b.folder("a");
    let pushed = [focus("proj", "cody", Some(&a))];

    b.handle.on_registry_push(false, &pushed, &[]);
    assert!(!b.path.exists(), "no file is created");
    assert!(b.handle.book().registry.is_empty());

    // And an existing book is left exactly as it was.
    b.handle.on_registry_push(true, &pushed, &[]);
    let before = std::fs::read(&b.path).unwrap();
    let other = b.folder("other");
    b.handle.on_registry_push(
        false,
        &[
            focus("proj", "cody", Some(&other)),
            focus("intruder", "cody", Some(&other)),
        ],
        &[],
    );
    assert_eq!(std::fs::read(&b.path).unwrap(), before, "byte for byte");
    assert_eq!(b.tags_on_disk(), ["proj"]);
    assert_eq!(
        b.handle.book().entry("proj").unwrap().cwd,
        a.to_string_lossy()
    );
}

#[test]
fn entries_with_an_unknown_agent_a_bad_folder_or_a_built_in_tag_are_never_stored() {
    let b = Bare::new();
    let a = b.folder("a");
    let missing = b.dir.path().join("missing");
    let mut relative = focus("relative", "cody", None);
    relative.cwd = Some("relative/dir".into());
    let mut parent = focus("parent", "cody", None);
    parent.cwd = Some(format!("{}/../a", b.dir.path().display()));

    b.handle.on_registry_push(
        true,
        &[
            focus("unknown-agent", "no-such-agent", Some(&a)),
            relative,
            parent,
            focus("missing-dir", "cody", Some(&missing)),
            focus("no-cwd", "cody", None),
            focus("fred", "cody", Some(&a)),
            focus("custom", "perri", Some(&a)),
            focus("good", "cody", Some(&a)),
        ],
        &[],
    );

    assert_eq!(b.tags_on_disk(), ["good"]);
    assert_eq!(
        b.handle
            .book()
            .registry
            .iter()
            .map(|e| e.tag.as_str())
            .collect::<Vec<_>>(),
        ["good"]
    );
}

#[test]
fn an_oversize_book_file_is_refused_and_renamed_bad() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nostromo").join(BOOK_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let padding = "x".repeat(300 * 1024);
    std::fs::write(
        &path,
        format!(r#"{{"version":1,"registry":[],"state":{{}},"padding":"{padding}"}}"#),
    )
    .unwrap();

    let (handle, _input) = AutostartHandle::new(path.clone(), validator(), Config::default());

    assert!(handle.book().registry.is_empty(), "treated as empty");
    assert!(!path.exists(), "the oversize file is not kept in place");
    let bad: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".bad"))
        .collect();
    assert_eq!(bad.len(), 1, "renamed .bad: {bad:?}");

    // The daemon carries on: the next honest push writes a fresh book.
    let a = dir.path().join("a");
    std::fs::create_dir_all(&a).unwrap();
    handle.on_registry_push(true, &[focus("proj", "cody", Some(&a))], &[]);
    assert_eq!(Book::load(&path, &validator()).registry.len(), 1);
}

#[test]
fn a_hand_edited_book_entry_with_a_missing_folder_is_skipped_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nostromo").join(BOOK_FILE);
    let good = dir.path().join("good");
    std::fs::create_dir_all(&good).unwrap();
    let entry = |tag: &str, cwd: &Path| BookEntry {
        tag: tag.into(),
        agent_name: "cody".into(),
        view_name: tag.into(),
        cwd: cwd.to_string_lossy().into_owned(),
        no_codebase: false,
        keep_running: true,
        extra: Map::new(),
    };
    Book {
        registry: vec![
            entry("kept", &good),
            entry("lost", &dir.path().join("deleted-folder")),
        ],
        ..Book::default()
    }
    .save(&path)
    .unwrap();

    let (handle, _input) = AutostartHandle::new(path, validator(), Config::default());

    let tags: Vec<String> = handle.book().registry.into_iter().map(|e| e.tag).collect();
    assert_eq!(tags, ["kept"]);
}

#[test]
fn an_empty_push_or_one_of_built_ins_only_does_not_empty_the_book() {
    let b = Bare::new();
    let (a, c) = (b.folder("a"), b.folder("c"));
    b.handle.on_registry_push(
        true,
        &[
            focus("one", "cody", Some(&a)),
            focus("two", "cody", Some(&c)),
        ],
        &[],
    );

    b.handle.on_registry_push(true, &[], &[]);
    assert_eq!(b.tags_on_disk(), ["one", "two"]);

    b.handle
        .on_registry_push(true, &[focus("fred", "fred", Some(&a))], &[]);
    assert_eq!(b.tags_on_disk(), ["one", "two"]);
}

#[test]
fn a_focus_that_departed_leaves_the_book_whoever_pushed() {
    let b = Bare::new();
    let (a, c) = (b.folder("a"), b.folder("c"));
    b.handle.on_registry_push(
        true,
        &[
            focus("one", "cody", Some(&a)),
            focus("two", "cody", Some(&c)),
        ],
        &[],
    );

    // A push that is not the app's schema-2 list, naming a departure.
    b.handle.on_registry_push(false, &[], &["one".to_owned()]);

    assert_eq!(b.tags_on_disk(), ["two"]);
    assert_eq!(
        b.handle
            .book()
            .registry
            .iter()
            .map(|e| e.tag.as_str())
            .collect::<Vec<_>>(),
        ["two"]
    );
}

// ── a push starts what the book has not seen ────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_focus_the_app_pushes_for_the_first_time_is_started() {
    let rig = Rig::new(&[]);
    let folder = rig.dir.path().join("fresh-work");
    std::fs::create_dir_all(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    std::fs::write(
        rig.dir.path().join("sessions.json"),
        r#"{"fresh": "sid-fresh"}"#,
    )
    .unwrap();

    rig.handle
        .on_registry_push(true, &[focus("fresh", "cody", Some(&folder))], &[]);
    rig.settle().await;

    assert!(rig.mgr.lock().unwrap().has_live_session("fresh"));
    assert_eq!(
        rig.handle.state_msg().entries_of()[0].last_outcome,
        Some(AutostartOutcome::Started)
    );
    rig.eventually("the fake to start", || folder.join(".starts").exists())
        .await;
}

trait EntriesOf {
    fn entries_of(self) -> Vec<AutostartEntryState>;
}

impl EntriesOf for ServerMsg {
    fn entries_of(self) -> Vec<AutostartEntryState> {
        match self {
            ServerMsg::SessionAutostartState { entries, .. } => entries,
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_focus_missing_from_the_apps_latest_list_is_not_started_by_a_notice() {
    let rig = Rig::new(&["mike", "alpha"]);
    rig.push_registry(&["mike", "alpha"]);
    rig.push_registry(&["mike"]);

    rig.notice("alpha").await;

    assert!(!rig.live("alpha"));
    assert_eq!(rig.outcome("alpha"), Some(AutostartOutcome::NotEligible));
    rig.notice("mike").await;
    assert!(rig.live("mike"));
}

// ── 7. close versus truncation ──────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_focus_missing_from_two_pushes_in_a_row_leaves_the_book_and_is_never_started_again() {
    let rig = Rig::new(&["gone", "stays", "also"]);
    rig.push_registry(&["gone", "stays", "also"]);

    rig.push_registry(&["stays", "also"]);
    assert!(
        Book::load(&rig.book_path, &validator())
            .entry("gone")
            .is_some(),
        "one push missing it is not enough"
    );

    rig.push_registry(&["stays", "also"]);
    let book = Book::load(&rig.book_path, &validator());
    assert!(book.entry("gone").is_none(), "gone from the file");
    assert!(book.entry("stays").is_some() && book.entry("also").is_some());

    // Not by boot, not by a notice.
    rig.handle.boot();
    rig.notice("gone").await;
    rig.advance(secs(10)).await;
    assert!(!rig.live("gone"));
    assert_eq!(rig.starts("gone"), 0);
    assert!(rig.live("stays"), "the others are unaffected");
}

#[tokio::test(start_paused = true)]
async fn one_truncated_push_does_not_empty_the_book() {
    let rig = Rig::new(&["one", "two", "three"]);
    rig.push_registry(&["one", "two", "three"]);

    // The app, before it has loaded anything, pushes built-ins only.
    let fred = focus("fred", "fred", Some(rig.dir.path()));
    let (_, departed) = rig
        .mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![fred.clone()]);
    assert!(departed.is_empty(), "one push never closes a focus");
    rig.handle.on_registry_push(true, &[fred], &departed);

    let tags: Vec<String> = Book::load(&rig.book_path, &validator())
        .registry
        .into_iter()
        .map(|e| e.tag)
        .collect();
    assert_eq!(tags, ["one", "two", "three"]);

    // The next full push finds them all still wanted.
    rig.push_registry(&["one", "two", "three"]);
    rig.handle.boot();
    rig.settle().await;
    rig.advance_until_live(&["one", "two", "three"]).await;
}

// ── 8, 9, 10, 12. notices and sessions ──────────────────────────────────────

fn rig_with_engine(tags: &[&str], opted_out: &[&str]) -> Rig {
    Rig::build(Spec {
        tags,
        opted_out,
        with_engine: true,
        ..Spec::default()
    })
}

#[tokio::test(start_paused = true)]
async fn a_notice_does_not_wake_an_opted_out_focus_and_stays_held() {
    let rig = rig_with_engine(&["quiet-one"], &["quiet-one"]);
    rig.handle.boot();

    rig.notify(&[job("quiet-one", "j1")]);
    rig.settle().await;

    assert!(!rig.live("quiet-one"), "opted out: not started");
    assert_eq!(rig.starts("quiet-one"), 0);
    assert_eq!(rig.outcome("quiet-one"), Some(AutostartOutcome::OptedOut));
    assert_eq!(
        rig.notice_status("j1"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning)),
        "its notice waits for a session"
    );
    let held = rig
        .engine()
        .focus_state("quiet-one")
        .and_then(|f| f.held)
        .expect("the focus shows a hold");
    assert_eq!(held.reason, NoticeReason::SessionNotRunning);
    assert_eq!(held.count, 1);
}

#[tokio::test(start_paused = true)]
async fn a_held_notice_is_delivered_once_with_no_user_turn_when_the_app_opens_the_focus() {
    let rig = rig_with_engine(&["quiet-one"], &["quiet-one"]);
    rig.notify(&[job("quiet-one", "j1")]);
    rig.settle().await;
    assert_eq!(
        rig.notice_status("j1"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );

    rig.open_in_app("quiet-one");
    rig.eventually("the notice to reach the session", || {
        told(&rig.stdin("quiet-one")) >= 1
    })
    .await;

    // Exactly once, and nothing else was written.
    std::thread::sleep(Duration::from_millis(400));
    rig.settle().await;
    let stdin = rig.stdin("quiet-one");
    assert_eq!(told(&stdin), 1, "{stdin}");
    assert_eq!(
        stdin.lines().count(),
        1,
        "no user turn was written: {stdin}"
    );
    rig.engine().session_started("quiet-one");
    rig.advance(mins(30)).await;
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(told(&rig.stdin("quiet-one")), 1, "never told again");
}

#[tokio::test(start_paused = true)]
async fn a_wake_notice_for_an_eligible_focus_with_no_session_starts_it_and_is_told_once() {
    let rig = rig_with_engine(&["mike"], &[]);
    // No boot: the session is simply not running.
    assert!(!rig.live("mike"));

    rig.notify(&[job("mike", "j1")]);
    rig.settle().await;
    assert!(
        rig.live("mike"),
        "the notice queued the focus and the runner started it"
    );
    assert_eq!(rig.outcome("mike"), Some(AutostartOutcome::Started));
    assert_eq!(
        rig.entry("mike").last_trigger,
        Some(AutostartTrigger::Notice)
    );

    rig.eventually("the notice to reach the session", || {
        told(&rig.stdin("mike")) >= 1
    })
    .await;
    std::thread::sleep(Duration::from_millis(400));
    rig.settle().await;
    let stdin = rig.stdin("mike");
    assert_eq!(told(&stdin), 1, "told exactly once: {stdin}");
    assert!(stdin.contains("j1"), "{stdin}");
    assert!(
        rig.argv("mike").iter().any(|a| a == "sid-mike"),
        "and it resumed the stored session"
    );
}

#[tokio::test(start_paused = true)]
async fn a_quiet_notice_never_starts_a_session() {
    let rig = rig_with_engine(&["mike"], &[]);
    rig.set_mode("mike", NotifyLevel::Quiet);

    rig.notify(&[job("mike", "j1")]);
    rig.advance(mins(5)).await;

    assert!(!rig.live("mike"));
    assert_eq!(rig.starts("mike"), 0);
    assert_eq!(rig.outcome("mike"), None, "the runner was never asked");
    assert_eq!(
        rig.notice_status("j1"),
        (NoticeStatus::Held, Some(NoticeReason::Quiet))
    );
}

#[tokio::test(start_paused = true)]
async fn on_start_a_quiet_notice_still_waits_for_a_turn() {
    let rig = rig_with_engine(&["mike"], &[]);
    rig.set_mode("mike", NotifyLevel::Quiet);
    rig.notify(&[job("mike", "j1")]);
    rig.settle().await;

    // The focus is started for another reason (the boot).
    rig.handle.boot();
    rig.settle().await;
    rig.wait_for_start("mike", 1).await;
    std::thread::sleep(Duration::from_millis(400));
    rig.settle().await;

    assert_eq!(
        rig.stdin("mike"),
        "",
        "Quiet is delivered at a turn, not at a start"
    );
    assert_eq!(
        rig.notice_status("j1"),
        (NoticeStatus::Held, Some(NoticeReason::Quiet))
    );
}

// ── 13. the operator's stop ─────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn after_the_operator_stops_a_session_neither_a_boot_nor_a_notice_starts_it() {
    let rig = Rig::new(&["mike"]);
    rig.handle.boot();
    rig.settle().await;
    rig.wait_for_start("mike", 1).await;

    rig.mgr.lock().unwrap().stop("mike");
    rig.eventually("the session to stop", || !rig.live("mike"))
        .await;
    rig.settle().await;
    rig.advance(mins(10)).await; // well past any floor

    rig.handle.boot();
    rig.settle().await;
    assert!(!rig.live("mike"), "a boot does not start it");
    assert_eq!(rig.outcome("mike"), Some(AutostartOutcome::StoppedByUser));

    rig.notice("mike").await;
    assert!(!rig.live("mike"), "a notice does not start it");
    assert_eq!(rig.starts("mike"), 1);
    assert_eq!(
        rig.entry("mike").last_trigger,
        Some(AutostartTrigger::Notice)
    );
    assert_eq!(rig.outcome("mike"), Some(AutostartOutcome::StoppedByUser));
}

#[tokio::test(start_paused = true)]
async fn the_operator_opening_a_stopped_focus_again_makes_it_eligible_again() {
    let rig = Rig::new(&["mike"]);
    rig.handle.boot();
    rig.settle().await;
    rig.mgr.lock().unwrap().stop("mike");
    rig.eventually("the session to stop", || !rig.live("mike"))
        .await;
    rig.settle().await;

    rig.open_in_app("mike");
    rig.settle().await;
    rig.make_children_exit("mike");
    rig.eventually("the session to exit", || !rig.live("mike"))
        .await;
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;
    rig.let_children_live("mike");
    rig.advance(mins(10)).await;

    rig.notice("mike").await;
    assert!(rig.live("mike"), "the stop no longer applies");
}

// ── 14. an auto-start is a manual start ─────────────────────────────────────

struct Snapshot {
    info: serde_json::Value,
    argv: Vec<String>,
    sensitive: bool,
    restrictions: String,
}

fn restrictions() -> SessionRestrictions {
    SessionRestrictions {
        builtin_tools: vec!["Read".into()],
        allowed_tools: vec!["mcp__nostromo__sample_tool".into()],
        max_budget_usd: Some(1.5),
        model: Some("sonnet".into()),
        prompts_to_broker: false,
        agent_definition: None,
        env: Vec::new(),
    }
}

async fn start_one(auto: bool, restricted: bool) -> Snapshot {
    let rig = Rig::new(&["twin"]);
    if restricted {
        rig.mgr.lock().unwrap().restrict_tag("twin", restrictions());
    }
    let folder = rig.folder("twin").to_path_buf();
    {
        let mut mgr = rig.mgr.lock().unwrap();
        if auto {
            mgr.autostart_session("twin".into(), "cody".into(), "View twin".into(), folder)
                .expect("autostart");
        } else {
            mgr.spawn_session_requested(
                "twin".into(),
                "cody".into(),
                "View twin".into(),
                Some(folder),
                None,
                false,
                false,
            )
            .expect("spawn");
        }
    }
    rig.wait_for_start("twin", 1).await;
    let mgr = rig.mgr.lock().unwrap();
    let mut info = serde_json::to_value(mgr.list().remove(0)).unwrap();
    // A per-run id, not a fact about the start.
    info.as_object_mut().unwrap().remove("activity_epoch");
    Snapshot {
        info,
        sensitive: mgr.sensitive_tags().tag_is_sensitive("twin"),
        restrictions: format!("{:?}", mgr.restrictions_for("twin")),
        argv: rig.argv("twin"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_auto_started_session_looks_exactly_like_one_the_app_started() {
    let auto = start_one(true, false).await;
    let manual = start_one(false, false).await;

    assert_eq!(auto.info, manual.info, "SessionInfo");
    assert_eq!(auto.argv, manual.argv, "the arguments the CLI was given");
    assert_eq!(auto.sensitive, manual.sensitive);
    assert_eq!(auto.restrictions, manual.restrictions);
    assert!(auto.argv.iter().any(|a| a == "sid-twin"));
}

#[tokio::test(start_paused = true)]
async fn an_auto_started_restricted_session_keeps_its_restrictions_and_its_sensitivity_mark() {
    let auto = start_one(true, true).await;
    let manual = start_one(false, true).await;

    assert_eq!(auto.info, manual.info);
    assert_eq!(auto.argv, manual.argv);
    assert!(
        auto.sensitive && manual.sensitive,
        "marked by its restriction"
    );
    assert_eq!(auto.restrictions, manual.restrictions);
    assert!(
        auto.restrictions.contains("sample_tool"),
        "{}",
        auto.restrictions
    );
    assert!(
        auto.argv.iter().any(|a| a == "dontAsk"),
        "no bypass for a restricted session: {:?}",
        auto.argv
    );
}

// ── 15. ensure_session runs a focus where the registry says ─────────────────

#[tokio::test(start_paused = true)]
async fn ensure_session_runs_the_focus_in_the_folder_the_registry_names() {
    let rig = Rig::new(&["cwd-focus", "path-focus"]);
    let project = rig.dir.path().join("project-elsewhere");
    std::fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();

    // The registry names both a project path and a (different) folder.
    let mut with_cwd = focus("cwd-focus", "cody", Some(rig.folder("cwd-focus")));
    with_cwd.project_path = Some(project.to_string_lossy().into_owned());
    // A focus pushed by an older app: a project path only.
    let mut path_only = focus("path-focus", "cody", None);
    path_only.project_path = Some(rig.folder("path-focus").to_string_lossy().into_owned());
    rig.mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![with_cwd, path_only]);

    rig.mgr.lock().unwrap().ensure_session("cwd-focus").unwrap();
    rig.mgr
        .lock()
        .unwrap()
        .ensure_session("path-focus")
        .unwrap();

    rig.wait_for_start("cwd-focus", 1).await;
    rig.wait_for_start("path-focus", 1).await;
    assert!(
        !project.join(".starts").exists(),
        "the folder the app named wins over the project path"
    );
    assert!(
        rig.argv("path-focus").iter().any(|a| a == "sid-path-focus"),
        "and it still resumes the stored session"
    );
}

// ── 17. the log line ────────────────────────────────────────────────────────

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=");
    let start = line.find(&key)? + key.len();
    let rest = &line[start..];
    Some(rest.split_whitespace().next().unwrap_or(rest))
}

#[tokio::test(start_paused = true)]
async fn each_attempt_logs_one_line_with_only_the_tag_the_trigger_and_the_outcome() {
    let (log, _guard) = capture();
    let rig = Rig::build(Spec {
        tags: &["mike"],
        folder_of: Some(|_| "SECRET-CWD-1".into()),
        view_of: Some(|_| "SECRET-NAME-1".into()),
        ..Spec::default()
    });

    rig.handle.boot(); // started
    rig.settle().await;
    rig.advance(secs(3)).await;
    rig.notice("mike").await; // already running
    rig.handle.notice("mike"); // and again
    rig.settle().await;

    let lines = autostart_lines(&log);
    assert_eq!(lines.len(), 3, "one line per attempt: {lines:#?}");
    let seen: Vec<(Option<&str>, Option<&str>, Option<&str>)> = lines
        .iter()
        .map(|l| (field(l, "tag"), field(l, "trigger"), field(l, "outcome")))
        .collect();
    assert_eq!(
        seen,
        [
            (Some("mike"), Some("boot"), Some("started")),
            (Some("mike"), Some("notice"), Some("already_running")),
            (Some("mike"), Some("notice"), Some("already_running")),
        ]
    );
    for line in &lines {
        assert!(
            line.ends_with(&format!(
                "session autostart tag={} trigger={} outcome={}",
                field(line, "tag").unwrap(),
                field(line, "trigger").unwrap(),
                field(line, "outcome").unwrap()
            )),
            "nothing but those three facts: {line}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn no_line_the_runner_logs_carries_a_name_a_folder_or_an_error_text() {
    let (log, _guard) = capture();
    let rig = Rig::build(Spec {
        tags: &["mike"],
        broken_claude: true,
        folder_of: Some(|_| "SECRET-CWD-1".into()),
        view_of: Some(|_| "SECRET-NAME-1".into()),
        ..Spec::default()
    });

    rig.handle.boot(); // the spawn fails: no such claude (SECRET-ERR-1 in its path)
    rig.settle().await;
    rig.advance(secs(3)).await;
    rig.notice("mike").await;

    assert_eq!(rig.outcome("mike"), Some(AutostartOutcome::Failed));
    let lines = autostart_lines(&log);
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(lines.iter().all(|l| field(l, "outcome") == Some("failed")));

    let runner: Vec<String> = log
        .text()
        .lines()
        .filter(|l| l.contains("session_autostart:"))
        .map(str::to_owned)
        .collect();
    assert!(!runner.is_empty());
    for line in &runner {
        for planted in ["SECRET-NAME-1", "SECRET-CWD-1", "SECRET-ERR-1", "secret-"] {
            assert!(
                !line.to_lowercase().contains(&planted.to_lowercase()),
                "{planted} reached a runner log line: {line}"
            );
        }
    }
}

#[test]
fn a_skipped_book_entry_is_logged_by_its_reason_alone() {
    let (log, _guard) = capture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let secret_folder = dir.path().join("SECRET-CWD-2");
    Book {
        registry: vec![BookEntry {
            tag: "mike".into(),
            agent_name: "cody".into(),
            view_name: "SECRET-NAME-2".into(),
            cwd: secret_folder.to_string_lossy().into_owned(),
            no_codebase: false,
            keep_running: true,
            extra: Map::new(),
        }],
        ..Book::default()
    }
    .save(&path)
    .unwrap();

    let (handle, _input) = AutostartHandle::new(path, validator(), Config::default());

    assert!(handle.book().registry.is_empty());
    let skipped: Vec<String> = log
        .text()
        .lines()
        .filter(|l| l.contains("autostart entry skipped"))
        .map(|l| l.replace('"', ""))
        .collect();
    assert_eq!(skipped.len(), 1, "{skipped:#?}");
    assert_eq!(field(&skipped[0], "reason"), Some("bad_cwd"));
    assert!(!skipped[0].contains("SECRET"), "{}", skipped[0]);
}

// ── 9. the queue never strands a focus, and says why each one waits ─────────

fn names(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("f{i:02}")).collect()
}

#[tokio::test(start_paused = true)]
async fn twenty_two_focuses_with_memory_tight_after_some_start_each_wait_with_a_reason_and_start_when_it_clears(
) {
    let tags = names(22);
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let rig = Rig::build(Spec {
        tags: &refs,
        stagger_secs: 1,
        ..Spec::default()
    });
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(13)).await;
    set_memory(&rig, MemorySignal::Elevated);
    rig.advance(secs(10)).await;
    let started = rig.live_tags().len();
    assert!(
        (10..22).contains(&started),
        "some started before the squeeze: {started}"
    );

    // Minutes later: the rest still wait, and each says why.
    rig.advance(mins(5)).await;
    assert_eq!(rig.live_tags().len(), started);
    for tag in &tags[started..] {
        let e = rig.entry(tag);
        assert_eq!(e.waiting, Some(AutostartWaitReason::LowMemory), "{tag}");
        assert_eq!(e.last_outcome, None, "{tag} was never attempted");
    }
    for tag in &tags[..started] {
        assert_eq!(rig.entry(tag).waiting, None, "{tag} is running");
    }
    assert_eq!(rig.waiting().map(|w| w.count), Some((22 - started) as u32));

    // Memory clears: every one starts, and nothing waits any more.
    set_memory(&rig, MemorySignal::Normal);
    rig.advance(mins(2)).await;
    assert_eq!(rig.live_tags(), tags);
    assert!(rig.waiting().is_none());
    for tag in &tags {
        assert_eq!(rig.entry(tag).waiting, None, "{tag}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_focus_queued_behind_the_stagger_says_it_is_staggering() {
    let tags = names(4);
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let rig = Rig::build(Spec {
        tags: &refs,
        stagger_secs: 3,
        ..Spec::default()
    });
    rig.handle.boot();
    rig.settle().await;
    assert!(rig.live("f01"));
    assert_eq!(rig.entry("f01").waiting, None);
    for tag in &tags[1..] {
        assert_eq!(
            rig.entry(tag).waiting,
            Some(AutostartWaitReason::Staggering),
            "{tag}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_focuses_refused_for_the_limit_are_shown_as_waiting_for_it() {
    let tags = names(5);
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    let rig = Rig::build(Spec {
        tags: &refs,
        max: 3,
        stagger_secs: 1,
        ..Spec::default()
    });
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(20)).await;
    assert_eq!(rig.live_tags(), tags[..3]);
    for tag in &tags[3..] {
        assert_eq!(
            rig.entry(tag).waiting,
            Some(AutostartWaitReason::Limit),
            "{tag}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_focus_stranded_without_a_session_or_a_trigger_is_started_by_the_sweep() {
    let rig = Rig::build(Spec {
        tags: &["f01", "f02", "f03"],
        stagger_secs: 3,
        sweep: true,
        ..Spec::default()
    });
    // The app already had all three open when the daemon booted, so boot
    // queued nothing to start; then every session ended with no notice.
    for tag in ["f01", "f02", "f03"] {
        rig.open_in_app(tag);
    }
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(10)).await;
    for tag in ["f01", "f02", "f03"] {
        assert_eq!(rig.outcome(tag), Some(AutostartOutcome::AlreadyRunning));
        rig.make_children_exit(tag);
    }
    for tag in ["f01", "f02", "f03"] {
        rig.eventually("exit", || !rig.live(tag)).await;
    }
    for tag in ["f01", "f02", "f03"] {
        rig.let_children_live(tag);
    }
    rig.mgr.lock().unwrap().reap_and_recover();
    rig.settle().await;
    assert!(rig.live_tags().is_empty(), "nothing has asked for them yet");

    // A minute of quiet, then a sweep queues them: one start per stagger.
    for _ in 0..120 {
        if !rig.live_tags().is_empty() {
            break;
        }
        rig.advance(secs(1)).await;
    }
    let first = rig.live_tags();
    assert_eq!(first.len(), 1, "one start, then the stagger: {first:?}");
    rig.advance(secs(2)).await;
    assert_eq!(rig.live_tags().len(), 1, "still inside the stagger");
    rig.advance(secs(1)).await;
    assert_eq!(rig.live_tags().len(), 2);
    rig.advance(secs(3)).await;
    assert_eq!(rig.live_tags().len(), 3);
    assert_eq!(rig.entry("f01").last_trigger, Some(AutostartTrigger::Sweep));
}

#[tokio::test(start_paused = true)]
async fn the_sweep_leaves_alone_what_the_operator_stopped_and_what_is_held() {
    let rig = Rig::build(Spec {
        tags: &["f01", "f02"],
        sweep: true,
        ..Spec::default()
    });
    rig.handle.boot();
    rig.settle().await;
    rig.advance(secs(10)).await;
    assert_eq!(rig.live_tags().len(), 2);

    rig.mgr.lock().unwrap().stop("f01");
    rig.eventually("f01 to stop", || !rig.live("f01")).await;
    rig.settle().await;
    rig.advance(mins(10)).await;
    assert!(!rig.live("f01"), "stopped by the operator stays stopped");
    assert!(rig.live("f02"));
}

#[tokio::test(start_paused = true)]
async fn the_sweep_does_nothing_before_the_daemon_is_told_to_boot() {
    let rig = Rig::build(Spec {
        tags: &["f01"],
        sweep: true,
        ..Spec::default()
    });
    rig.advance(mins(3)).await;
    assert!(rig.live_tags().is_empty());
}
