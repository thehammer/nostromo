//! A Perri run whose session says more than the event stream holds still ends
//! for the reason its session gave.
//!
//! The session's events reach the run through a bounded broadcast. When the
//! run falls behind, events are lost, the turn's result among them perhaps,
//! and the run asks the session what happened instead. The result it reports
//! must be the real one: an error or a reached spend cap that was lost is not
//! a clean finish that cost nothing.
//!
//! End to end over a fake `claude` and the production `SessionManagerRunHost`.
//! The lag is made, not hoped for: these tests run on a current-thread
//! runtime, and `LagHost::send` blocks that one thread until the whole turn
//! has been read (the session's reader is on a blocking thread of its own), so
//! the task that listens for the run cannot take a single event before then.
//! A second subscription made at the same moment, and left alone just as long,
//! shows what was lost.

#[path = "support/perri_run_fakes.rs"]
mod fakes;
use fakes::{by_mac, engine, eventually, queue_1_to, FakePreflight};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use nostromo::ipc::session_manager::{
    SessionEvent, SessionManager, SessionRestrictions, CLAUDE_BIN_ENV,
};
use nostromo::ipc::stream_json::{SessionState, TurnDelta};
use nostromo::perri_run::{
    default_perri_run_restrictions, DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner,
    RunFailure, RunState, RunnerDeps, SessionManagerRunHost, SessionSignal, StartOutcome,
    StopDetail, PERRI_RUN_TAG,
};
use tokio::sync::broadcast::error::TryRecvError;
use tokio::sync::{broadcast, mpsc, watch};

/// More events than the broadcast holds (512).
const FLOOD: usize = 700;

/// The text of the last line of every scripted turn that goes on after its result.
const LAST_LINE: &str = "the-last-line-of-this-turn";

// ── a fake claude that plays the turn in its working directory ────────────────

/// At its first user message it prints `turn.jsonl` from its working directory.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*) cat ./turn.jsonl; break ;;
  esac
done
while IFS= read -r line; do :; done
"#;

fn install_fake_claude() {
    static INSTALLED: OnceLock<PathBuf> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("nostromo-perri-run-lag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("fake claude dir");
        let script = dir.join("claude");
        std::fs::write(&script, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var(CLAUDE_BIN_ENV, &script);
        script
    });
}

const SUCCESS: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"total_cost_usd":1.5}"#;
const ERROR: &str = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":5,"total_cost_usd":2.5}"#;
const SPEND_CAP: &str = r#"{"type":"result","subtype":"error_max_budget_usd","is_error":true,"duration_ms":5,"total_cost_usd":4.2}"#;

/// Which of the turn's events are lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lost {
    /// The start of the turn; its result is still in the stream.
    TheBeginning,
    /// The result too: a subagent's lines go on after it. They append to the
    /// ended turn and start none.
    TheResult,
}

/// A subagent the turn left running in the background (its start is lost too).
const SUBAGENT_STARTED: &str = r#"{"type":"system","subtype":"task_started","task_id":"agt5r1w3d","description":"Read the change","task_type":"local_agent","is_backgrounded":true,"tool_use_id":"toolu_sample"}"#;

fn turn(result: &str, lost: Lost) -> String {
    let echo = r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"go"}}"#;
    let line = |text: &str, parent: &str| {
        format!(
            r#"{{"type":"assistant"{parent},"message":{{"content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    };
    let mut lines = vec![echo.to_owned()];
    match lost {
        Lost::TheBeginning => {
            lines.extend((0..FLOOD).map(|n| line(&format!("line {n}"), "")));
            lines.push(result.to_owned());
        }
        Lost::TheResult => {
            let parent = r#","parent_tool_use_id":"toolu_sample""#;
            lines.push(result.to_owned());
            lines.extend((0..FLOOD).map(|n| line(&format!("line {n}"), parent)));
            lines.push(line(LAST_LINE, parent));
        }
    }
    lines.join("\n") + "\n"
}

// ── the production host, made to lag ──────────────────────────────────────────

struct Probes {
    /// Read while the turn runs, to know when it is over.
    watch: broadcast::Receiver<SessionEvent>,
    /// Left alone like the run's own subscription.
    twin: broadcast::Receiver<SessionEvent>,
}

/// `SessionManagerRunHost`, with the turn to play and a `send` that returns
/// only once the session's reader has read all of it.
struct LagHost {
    inner: SessionManagerRunHost,
    mgr: Arc<Mutex<SessionManager>>,
    turn: String,
    lost: Lost,
    probes: Mutex<Option<Probes>>,
    dir: tempfile::TempDir,
}

impl LagHost {
    fn new(result: &str, lost: Lost) -> Arc<LagHost> {
        Self::playing(turn(result, lost), lost)
    }

    fn playing(turn: String, lost: Lost) -> Arc<LagHost> {
        install_fake_claude();
        let dir = tempfile::tempdir().unwrap();
        let agent_file = dir.path().join("perri.md");
        std::fs::write(
            &agent_file,
            "---\nname: perri\ndescription: Sample reviewer\n---\nReview.\n",
        )
        .unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("daemon-sessions.json"),
        )));
        Arc::new(LagHost {
            inner: SessionManagerRunHost::new(Arc::clone(&mgr), agent_file),
            mgr,
            turn,
            lost,
            probes: Mutex::new(None),
            dir,
        })
    }

    fn mgr(&self) -> MutexGuard<'_, SessionManager> {
        self.mgr.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Block this thread (no await: no other task of the runtime runs) until
    /// the turn has been read and the session is idle.
    fn wait_until_the_turn_is_read(&self, watch: &mut broadcast::Receiver<SessionEvent>) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut read = false;
        loop {
            match watch.try_recv() {
                Ok(SessionEvent::Delta(TurnDelta::TurnCompleted { .. })) => {
                    read |= self.lost == Lost::TheBeginning;
                }
                Ok(event @ SessionEvent::Delta(TurnDelta::BlockAppended { .. })) => {
                    read |= format!("{event:?}").contains(LAST_LINE);
                }
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Closed) => panic!("the session went away"),
                Err(TryRecvError::Empty) => {
                    let state = self.mgr().live_session_state(PERRI_RUN_TAG);
                    if read && state == Some(SessionState::Idle) {
                        return;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the fake turn was not read in time (read: {read}, state: {state:?})"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// The twin subscription lost events, and exactly the ones this test means.
    fn assert_it_lagged(&self, twin: &mut broadcast::Receiver<SessionEvent>) {
        assert!(
            matches!(twin.try_recv(), Err(TryRecvError::Lagged(_))),
            "nothing was lost: the test proves nothing"
        );
        let mut result_left = false;
        while let Ok(event) = twin.try_recv() {
            result_left |= matches!(event, SessionEvent::Delta(TurnDelta::TurnCompleted { .. }));
        }
        assert_eq!(
            result_left,
            self.lost == Lost::TheBeginning,
            "is the result still in the stream ({:?})",
            self.lost
        );
    }
}

impl Drop for LagHost {
    fn drop(&mut self) {
        self.mgr().kill_all_on_shutdown();
    }
}

impl PerriRunHost for LagHost {
    fn spawn(
        &self,
        tag: &str,
        agent: &str,
        view: &str,
        cwd: &Path,
        restrictions: &SessionRestrictions,
    ) -> Result<(), String> {
        std::fs::write(cwd.join("turn.jsonl"), &self.turn).map_err(|e| e.to_string())?;
        self.inner.spawn(tag, agent, view, cwd, restrictions)
    }

    fn signals(&self, tag: &str) -> Option<mpsc::UnboundedReceiver<SessionSignal>> {
        let signals = self.inner.signals(tag);
        let mgr = self.mgr();
        *self.probes.lock().unwrap() = Some(Probes {
            watch: mgr.subscribe_events(tag)?,
            twin: mgr.subscribe_events(tag)?,
        });
        signals
    }

    fn send(&self, tag: &str, text: &str) -> Result<(), String> {
        self.inner.send(tag, text)?;
        let mut probes = self
            .probes
            .lock()
            .unwrap()
            .take()
            .expect("signals before send");
        self.wait_until_the_turn_is_read(&mut probes.watch);
        self.assert_it_lagged(&mut probes.twin);
        Ok(())
    }

    fn stop(&self, tag: &str) {
        self.inner.stop(tag);
    }
}

// ── the first signal is the session's own result ──────────────────────────────

/// Play a turn that ends with `result`, lose events, and return the first
/// thing the run hears.
async fn first_signal(result: &str, lost: Lost) -> SessionSignal {
    let host = LagHost::new(result, lost);
    let mut signals = play(&host).await;
    tokio::time::timeout(Duration::from_secs(10), signals.recv())
        .await
        .unwrap_or_else(|_| panic!("{lost:?}: the run heard nothing about a turn that ended"))
        .expect("the signals are still open")
}

/// Start the session, send it its message and wait until its turn was read.
async fn play(host: &LagHost) -> mpsc::UnboundedReceiver<SessionSignal> {
    let cwd = host.dir.path().join("scratch");
    std::fs::create_dir(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    host.spawn(
        PERRI_RUN_TAG,
        "perri",
        "Perri run",
        &cwd,
        &default_perri_run_restrictions(),
    )
    .expect("the session starts");
    let signals = host.signals(PERRI_RUN_TAG).expect("a live session");
    host.send(PERRI_RUN_TAG, "go").expect("the message is sent");
    signals
}

const BOTH: [Lost; 2] = [Lost::TheBeginning, Lost::TheResult];

#[tokio::test(flavor = "current_thread")]
async fn a_spend_cap_reached_while_events_were_lost_is_budget_exhausted() {
    for lost in BOTH {
        assert_eq!(
            first_signal(SPEND_CAP, lost).await,
            SessionSignal::BudgetExhausted,
            "{lost:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_result_while_events_were_lost_is_an_error_turn_with_its_cost() {
    for lost in BOTH {
        assert_eq!(
            first_signal(ERROR, lost).await,
            SessionSignal::TurnEnded {
                error: true,
                cost_usd: 2.5,
                background: false,
            },
            "{lost:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_successful_result_while_events_were_lost_is_a_clean_turn_with_its_cost() {
    for lost in BOTH {
        assert_eq!(
            first_signal(SUCCESS, lost).await,
            SessionSignal::TurnEnded {
                error: false,
                cost_usd: 1.5,
                background: false,
            },
            "{lost:?}"
        );
    }
}

/// Like [`first_signal`], for a turn that left a subagent running, whose start
/// was lost as well. `None`: the run hears nothing (it goes on).
async fn first_signal_with_a_subagent_running(result: &str) -> Option<SessionSignal> {
    let turn = turn(result, Lost::TheResult);
    let (echo, rest) = turn.split_once('\n').unwrap();
    let host = LagHost::playing(
        format!("{echo}\n{SUBAGENT_STARTED}\n{rest}"),
        Lost::TheResult,
    );
    let mut signals = play(&host).await;
    tokio::time::timeout(Duration::from_millis(500), signals.recv())
        .await
        .ok()
        .flatten()
}

#[tokio::test(flavor = "current_thread")]
async fn a_subagent_whose_start_was_lost_still_keeps_the_run_going_but_not_past_its_spend_cap() {
    assert_eq!(first_signal_with_a_subagent_running(SUCCESS).await, None);
    assert_eq!(
        first_signal_with_a_subagent_running(SPEND_CAP).await,
        Some(SessionSignal::BudgetExhausted)
    );
}

// ── and so the run ends for that reason ───────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn a_run_that_reached_its_spend_cap_while_events_were_lost_is_stopped_not_done() {
    let host = LagHost::new(SPEND_CAP, Lost::TheResult);
    let root = host.dir.path();
    for d in ["state", "run-scratch", "projects"] {
        std::fs::create_dir(root.join(d)).unwrap();
    }
    let (_queue, queue) = watch::channel(Some(queue_1_to(2)));
    let runner = PerriRunner::open(RunnerDeps {
        host: Arc::clone(&host) as Arc<dyn PerriRunHost>,
        preflight: Arc::new(FakePreflight::default()),
        engine: engine(),
        queue,
        state_root: root.join("state"),
        scratch_root: Some(root.join("run-scratch")),
        projects_dir: Some(root.join("projects")),
        // Well over the turn's cost: only the result itself says "spend cap".
        config: PerriRunConfig {
            max_budget_usd: 25.0,
            ..PerriRunConfig::default()
        },
        denials: Arc::new(DenyCounter::default()),
    });

    let started = runner.start(by_mac()).await;
    assert!(
        matches!(started, StartOutcome::Started { .. }),
        "{started:?}"
    );
    eventually("the run to end", || {
        runner
            .current()
            .is_some_and(|r| r.state != RunState::Running)
    })
    .await;

    let run = runner.current().unwrap();
    assert_eq!(
        (run.state, run.failure, run.stop_detail),
        (
            RunState::Failed,
            Some(RunFailure::PerriStopped),
            Some(StopDetail::SpendCap)
        )
    );
}
