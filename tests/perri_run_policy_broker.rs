//! The run policy's hook in the approval broker.
//!
//! For the hidden `perri-run` session only, the broker resolves every
//! permission request itself, at once, with the policy's verdict: no card, no
//! pending count, no presenter, no device. The audit row says
//! `by_window = "perri-run-policy"`, and every denial is counted (the runner
//! reports them per decision). The guard still runs first. Any other tag,
//! Perri's own interactive session included, takes the normal path unchanged.
//!
//! Driven like `tests/approvals_broker.rs`: real broker, fake session sinks, a
//! presenter fake that records whether it was consulted and says it *can*
//! present (so a request that reaches it would be held), paused tokio time and
//! capped real-time polling.

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use nostromo::approvals::audit::{AuditFilter, AuditLog, Entry, Event};
use nostromo::approvals::broker::{
    ApprovalBroker, BrokerParts, Incoming, Presenter, SessionInfo, SessionSink, APPROVAL_TIMEOUT,
    APPROVAL_UNAVAILABLE_MESSAGE,
};
use nostromo::approvals::guard::{PaneInfo, PaneProbe, ProbeError, TmuxSocket, GUARD_MESSAGE};
use nostromo::approvals::request::{AskRule, SettingsSource};
use nostromo::ipc::protocol::ServerMsg;
use nostromo::perri_run::{deny_message, DenyCounter, DenyWhy};
use serde_json::{json, Value};
use tokio::sync::broadcast;

const RUN: &str = "perri-run";
const BARRIER: &str = "barrier";
const POLICY_WINDOW: &str = "perri-run-policy";

// ── test doubles ──────────────────────────────────────────────────────────────

/// A session's stdin: records every answer.
struct FakeSink {
    live: AtomicBool,
    writes: Mutex<Vec<(String, Value)>>,
}

impl FakeSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            live: AtomicBool::new(true),
            writes: Mutex::new(Vec::new()),
        })
    }

    fn writes(&self) -> Vec<(String, Value)> {
        self.writes.lock().unwrap().clone()
    }
}

impl SessionSink for FakeSink {
    fn live(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    fn respond(&self, cli_request_id: &str, response: &Value) -> io::Result<()> {
        self.writes
            .lock()
            .unwrap()
            .push((cli_request_id.to_owned(), response.clone()));
        Ok(())
    }
}

/// Records every tag it is consulted for; answers `hold` (the barrier tag is
/// always "no", so a request on it finishes every job queued before it).
struct RecordingPresenter {
    hold: bool,
    asked: Mutex<Vec<String>>,
}

impl RecordingPresenter {
    fn asked(&self, tag: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|t| *t == tag)
            .count()
    }
}

impl Presenter for RecordingPresenter {
    fn can_present(&self, tag: &str) -> bool {
        if tag == BARRIER {
            return false;
        }
        self.asked.lock().unwrap().push(tag.to_owned());
        self.hold
    }
}

/// No tmux panes, no processes.
struct NoPanes;

impl PaneProbe for NoPanes {
    fn pane(&self, _socket: &TmuxSocket, _target: &str) -> Result<Option<PaneInfo>, ProbeError> {
        Ok(None)
    }

    fn all_panes(&self, _socket: &TmuxSocket) -> Result<Vec<PaneInfo>, ProbeError> {
        Ok(Vec::new())
    }

    fn subtree_args(&self, _pid: u32) -> Result<Vec<String>, ProbeError> {
        Ok(Vec::new())
    }

    fn servers(&self, _extra_dirs: &[PathBuf]) -> Result<Vec<TmuxSocket>, ProbeError> {
        Ok(vec![TmuxSocket::Default])
    }
}

struct NoRules;

impl SettingsSource for NoRules {
    fn ask_rules(&self, _cwd: Option<&Path>) -> Vec<AskRule> {
        Vec::new()
    }
}

// ── requests ──────────────────────────────────────────────────────────────────

fn bash_request(tool_use_id: &str, command: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "display_name": "Bash",
        "input": { "command": command, "description": "run it" },
        "description": "run it",
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    })
}

fn read_request(tool_use_id: &str, file_path: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "Read",
        "display_name": "Read",
        "input": { "file_path": file_path },
        "description": format!("Read {file_path}"),
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    })
}

fn write_request(tool_use_id: &str, path: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "Write",
        "display_name": "Write",
        "input": { "file_path": path, "content": "x\n" },
        "description": format!("Write {path}"),
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    })
}

// ── the rig ───────────────────────────────────────────────────────────────────

struct Session {
    sink: Arc<FakeSink>,
    generation: u64,
}

struct Rig {
    broker: ApprovalBroker,
    presenter: Arc<RecordingPresenter>,
    denials: Arc<DenyCounter>,
    events: Mutex<broadcast::Receiver<ServerMsg>>,
    scratch: tempfile::TempDir,
    _audit_dir: tempfile::TempDir,
    sessions: Mutex<Vec<(String, Session)>>,
    barrier: Session,
    barriers: AtomicUsize,
}

impl Rig {
    /// A broker with the run session registered (its working directory is a
    /// fresh scratch directory) plus `others`, all in the same directory.
    fn new(hold: bool, others: &[&str]) -> Self {
        let audit_dir = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let presenter = Arc::new(RecordingPresenter {
            hold,
            asked: Mutex::new(Vec::new()),
        });
        let parts = BrokerParts {
            presenters: Default::default(),
            presenter: presenter.clone(),
            probe: Arc::new(|| Box::new(NoPanes)),
            settings: Arc::new(NoRules),
            timeout: APPROVAL_TIMEOUT,
        };
        let broker = ApprovalBroker::new(AuditLog::open(audit_dir.path()).unwrap(), parts);
        let denials = Arc::new(DenyCounter::default());
        broker.set_perri_run_denials(Arc::clone(&denials));
        let (tx, rx) = broadcast::channel(1024);
        broker.configure_broadcast(tx);

        let register = |tag: &str, agent: &str, cwd: &Path| {
            let sink = FakeSink::new();
            let generation = broker.register_session(
                SessionInfo {
                    tag: tag.into(),
                    agent: agent.into(),
                    session_id: Some(format!("sid-{tag}")),
                    cwd: Some(cwd.to_path_buf()),
                    guarded: true,
                },
                sink.clone(),
            );
            Session { sink, generation }
        };
        let mut sessions = vec![(RUN.to_owned(), register(RUN, "perri", scratch.path()))];
        for &tag in others {
            sessions.push((tag.to_owned(), register(tag, "perri", scratch.path())));
        }
        let barrier = register(BARRIER, "cody", Path::new("/work/proj"));
        Self {
            broker,
            presenter,
            denials,
            events: Mutex::new(rx),
            scratch,
            _audit_dir: audit_dir,
            sessions: Mutex::new(sessions),
            barrier,
            barriers: AtomicUsize::new(0),
        }
    }

    fn scratch(&self) -> &Path {
        self.scratch.path()
    }

    fn generation(&self, tag: &str) -> u64 {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t == tag)
            .map(|(_, s)| s.generation)
            .unwrap_or_else(|| panic!("no session {tag}"))
    }

    fn writes(&self, tag: &str) -> Vec<(String, Value)> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t == tag)
            .map(|(_, s)| s.sink.writes())
            .unwrap_or_else(|| panic!("no session {tag}"))
    }

    fn submit(&self, tag: &str, cli_request_id: &str, value: Value) {
        let generation = self.generation(tag);
        self.submit_raw(tag, generation, cli_request_id, value);
    }

    fn submit_raw(&self, tag: &str, generation: u64, cli_request_id: &str, value: Value) {
        assert!(
            self.broker
                .submit(Incoming::Request {
                    tag: tag.into(),
                    generation,
                    cli_request_id: cli_request_id.into(),
                    value,
                })
                .is_ok(),
            "the broker takes a request without waiting"
        );
    }

    fn entries(&self) -> Vec<Entry> {
        self.broker
            .audit()
            .read(everything(), &AuditFilter::default())
            .unwrap()
    }

    fn outcomes(&self, tool_use_id: &str) -> Vec<Entry> {
        self.entries()
            .into_iter()
            .filter(|e| {
                matches!(e.event, Event::Outcome { .. })
                    && e.tool_use_id.as_deref() == Some(tool_use_id)
            })
            .collect()
    }

    /// Wait (real time, capped) for the outcome of the request carrying `tool_use_id`.
    async fn wait_outcome(&self, tool_use_id: &str) -> Entry {
        wait_until(&format!("an outcome for {tool_use_id}"), || {
            self.outcomes(tool_use_id).into_iter().next()
        })
        .await
    }

    /// Returns once every job the worker had queued before this call is done.
    async fn barrier(&self) {
        let n = self.barriers.fetch_add(1, Ordering::SeqCst);
        let id = format!("barrier-{n}");
        self.submit_raw(
            BARRIER,
            self.barrier.generation,
            &id,
            bash_request(&id, "rm -rf /tmp/x/a"),
        );
        self.wait_outcome(&id).await;
    }

    /// Every broadcast so far.
    fn events(&self) -> Vec<ServerMsg> {
        let mut rx = self.events.lock().unwrap();
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            out.push(msg);
        }
        out
    }
}

fn everything() -> Range<DateTime<Utc>> {
    Utc::now() - ChronoDuration::days(2)..Utc::now() + ChronoDuration::days(2)
}

/// Real-time polling that never parks the (paused) runtime.
async fn wait_until<R>(what: &str, mut ready: impl FnMut() -> Option<R>) -> R {
    let start = Instant::now();
    loop {
        if let Some(v) = ready() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out (real time) waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
        tokio::task::yield_now().await;
    }
}

fn outcome_name(e: &Entry) -> &str {
    match &e.event {
        Event::Outcome { outcome, .. } => outcome,
        other => panic!("not an outcome: {other:?}"),
    }
}

fn outcome_window(e: &Entry) -> Option<&str> {
    match &e.event {
        Event::Outcome { by_window, .. } => by_window.as_deref(),
        other => panic!("not an outcome: {other:?}"),
    }
}

/// Was anything held for `tag`: a card or a pending count broadcast?
fn held_broadcasts(events: &[ServerMsg], tag: &str) -> usize {
    events
        .iter()
        .filter(|m| match m {
            ServerMsg::ApprovalRequest { tag: t, .. }
            | ServerMsg::ApprovalPending { tag: t, .. } => t == tag,
            _ => false,
        })
        .count()
}

#[track_caller]
fn assert_policy_deny(writes: &[(String, Value)], cli_request_id: &str, why: DenyWhy) {
    let answers: Vec<&Value> = writes
        .iter()
        .filter(|(id, _)| id == cli_request_id)
        .map(|(_, v)| v)
        .collect();
    assert_eq!(
        answers.len(),
        1,
        "one answer to {cli_request_id}: {writes:?}"
    );
    let response = answers[0];
    assert_eq!(response["behavior"], "deny", "{response}");
    assert_eq!(
        response["message"].as_str(),
        Some(deny_message(why).as_str()),
        "{response}"
    );
    assert!(
        response.get("updatedInput").is_none(),
        "a deny approves no input: {response}"
    );
}

// ── allowed: answered by the policy, nobody asked ─────────────────────────────

#[tokio::test(start_paused = true)]
async fn an_allowed_bash_call_from_the_run_is_allowed_once_by_the_policy_without_asking_anyone() {
    let rig = Rig::new(true, &[]);
    let value = bash_request("toolu_view", "gh pr view 1 --repo o/r");
    let input = value["input"].clone();

    rig.submit(RUN, "cli-1", value);
    let outcome = rig.wait_outcome("toolu_view").await;

    assert_eq!(
        rig.writes(RUN),
        [(
            "cli-1".to_owned(),
            json!({ "behavior": "allow", "updatedInput": input })
        )],
        "allowed with the input unchanged"
    );
    assert_eq!(outcome_name(&outcome), "allowed_once");
    assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert_eq!(outcome.tag.as_deref(), Some(RUN));
    assert_eq!(
        rig.presenter.asked(RUN),
        0,
        "the policy answers before any presenter is consulted"
    );
    assert_eq!(
        held_broadcasts(&rig.events(), RUN),
        0,
        "no card and no pending count for a run request"
    );
    assert_eq!(rig.denials.total(), 0, "an allowed call is not a denial");
    assert_eq!(rig.outcomes("toolu_view").len(), 1, "one outcome entry");
}

#[tokio::test(start_paused = true)]
async fn the_policy_answers_even_when_no_app_is_there_to_present() {
    // The run is unattended: the operator's app may be closed.
    let rig = Rig::new(false, &[]);

    rig.submit(
        RUN,
        "cli-a",
        bash_request("toolu_a", "gh pr checks 1 --repo o/r"),
    );
    rig.submit(
        RUN,
        "cli-d",
        bash_request("toolu_d", "gh pr comment 1 -b x"),
    );
    let allowed = rig.wait_outcome("toolu_a").await;
    let denied = rig.wait_outcome("toolu_d").await;

    assert_eq!(outcome_name(&allowed), "allowed_once");
    assert_eq!(outcome_window(&allowed), Some(POLICY_WINDOW));
    assert_eq!(outcome_window(&denied), Some(POLICY_WINDOW));
    let writes = rig.writes(RUN);
    let (_, a) = writes
        .iter()
        .find(|(id, _)| id == "cli-a")
        .expect("answered");
    assert_eq!(a["behavior"], "allow", "{a}");
    assert_policy_deny(&writes, "cli-d", DenyWhy::CommandNotAllowed);
    assert_eq!(rig.denials.total(), 1);
    assert_eq!(rig.presenter.asked(RUN), 0);
}

#[tokio::test(start_paused = true)]
async fn the_policy_judges_paths_against_the_run_session_s_working_directory() {
    let rig = Rig::new(true, &[]);
    let scratch = rig.scratch().display().to_string();
    let inside = format!("git -C {scratch}/r worktree add {scratch}/wt/pr1 abc");

    rig.submit(RUN, "cli-in", bash_request("toolu_in", &inside));
    rig.submit(
        RUN,
        "cli-out",
        bash_request("toolu_out", "git worktree add /tmp/outside-perri-run abc"),
    );

    let inside_outcome = rig.wait_outcome("toolu_in").await;
    let outside_outcome = rig.wait_outcome("toolu_out").await;
    assert_eq!(outcome_name(&inside_outcome), "allowed_once", "{inside}");
    assert_eq!(outcome_window(&inside_outcome), Some(POLICY_WINDOW));
    assert_eq!(outcome_window(&outside_outcome), Some(POLICY_WINDOW));
    assert_policy_deny(&rig.writes(RUN), "cli-out", DenyWhy::CommandNotAllowed);
    assert_eq!(rig.denials.total(), 1);
    assert_eq!(rig.presenter.asked(RUN), 0);
}

// ── denied: answered by the policy, counted ───────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_github_write_from_the_run_is_denied_by_the_policy_and_counted() {
    let rig = Rig::new(true, &[]);

    rig.submit(
        RUN,
        "cli-1",
        bash_request("toolu_approve", "gh pr review 1 --approve"),
    );
    let outcome = rig.wait_outcome("toolu_approve").await;

    assert_policy_deny(&rig.writes(RUN), "cli-1", DenyWhy::CommandNotAllowed);
    assert_eq!(
        rig.writes(RUN)[0].1["message"],
        "Not allowed in an unattended Perri review run (command_not_allowed). Use read-only commands; never post to GitHub."
    );
    assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert!(
        !outcome_name(&outcome).starts_with("allowed"),
        "{}",
        outcome_name(&outcome)
    );
    assert_eq!(rig.denials.total(), 1);
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
    assert_eq!(rig.outcomes("toolu_approve").len(), 1, "one outcome entry");
}

#[tokio::test(start_paused = true)]
async fn a_tool_other_than_bash_from_the_run_is_denied_tool_not_allowed_and_counted() {
    let rig = Rig::new(true, &[]);
    let path = rig.scratch().join("notes.md").display().to_string();

    rig.submit(RUN, "cli-w", write_request("toolu_write", &path));
    let outcome = rig.wait_outcome("toolu_write").await;

    assert_policy_deny(&rig.writes(RUN), "cli-w", DenyWhy::ToolNotAllowed);
    assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert_eq!(rig.denials.total(), 1);
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
}

#[tokio::test(start_paused = true)]
async fn a_read_of_the_operator_s_credentials_from_the_run_is_denied_path_not_allowed_and_counted()
{
    let rig = Rig::new(true, &[]);

    rig.submit(RUN, "cli-r", read_request("toolu_ssh", "~/.ssh/id_rsa"));
    let outcome = rig.wait_outcome("toolu_ssh").await;

    assert_policy_deny(&rig.writes(RUN), "cli-r", DenyWhy::PathNotAllowed);
    assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert!(
        !outcome_name(&outcome).starts_with("allowed"),
        "{}",
        outcome_name(&outcome)
    );
    assert_eq!(rig.denials.total(), 1);
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
}

#[tokio::test(start_paused = true)]
async fn a_read_inside_the_run_s_working_directory_is_allowed_once_by_the_policy_without_asking_anyone(
) {
    let rig = Rig::new(true, &[]);
    let file = rig
        .scratch()
        .join("wt")
        .join("pr1")
        .join("src")
        .join("lib.rs")
        .display()
        .to_string();
    let value = read_request("toolu_in", &file);
    let input = value["input"].clone();

    rig.submit(RUN, "cli-in", value);
    let outcome = rig.wait_outcome("toolu_in").await;

    assert_eq!(
        rig.writes(RUN),
        [(
            "cli-in".to_owned(),
            json!({ "behavior": "allow", "updatedInput": input })
        )],
        "allowed with the input unchanged"
    );
    assert_eq!(outcome_name(&outcome), "allowed_once");
    assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
    assert_eq!(rig.denials.total(), 0, "an allowed read is not a denial");
}

#[tokio::test(start_paused = true)]
async fn every_request_the_policy_judges_is_counted_as_a_call_and_only_the_denied_ones_as_denials()
{
    let rig = Rig::new(true, &[]);
    assert_eq!((rig.denials.calls(), rig.denials.total()), (0, 0));

    rig.submit(
        RUN,
        "cli-1",
        bash_request("toolu_1", "gh pr view 1 --repo o/r"),
    );
    rig.submit(RUN, "cli-2", bash_request("toolu_2", "gh pr merge 1"));
    rig.wait_outcome("toolu_1").await;
    rig.wait_outcome("toolu_2").await;

    assert_eq!(rig.denials.calls(), 2, "one allowed and one denied call");
    assert_eq!(rig.denials.total(), 1, "one denial");
}

#[tokio::test(start_paused = true)]
async fn a_request_from_another_session_is_not_counted_as_a_run_call() {
    // Nobody can be asked: the normal ending is approval_unavailable.
    let rig = Rig::new(false, &["perri-other"]);

    rig.submit(
        "perri-other",
        "cli-o",
        bash_request("toolu_o", "gh pr merge 1"),
    );
    rig.wait_outcome("toolu_o").await;

    assert_eq!(rig.denials.calls(), 0);
    assert_eq!(rig.denials.total(), 0);
}

#[tokio::test(start_paused = true)]
async fn only_denials_are_counted_each_with_its_own_reason() {
    let rig = Rig::new(true, &[]);

    rig.submit(
        RUN,
        "cli-1",
        bash_request("toolu_1", "gh pr diff 1 --repo o/r"),
    );
    rig.submit(RUN, "cli-2", bash_request("toolu_2", "gh pr merge 1"));
    rig.submit(
        RUN,
        "cli-3",
        bash_request("toolu_3", "rg -n foo | head -20"),
    );
    rig.submit(
        RUN,
        "cli-4",
        bash_request("toolu_4", "$(echo gh) pr review 1"),
    );
    rig.submit(RUN, "cli-5", bash_request("toolu_5", "echo x > f"));
    for id in ["toolu_1", "toolu_2", "toolu_3", "toolu_4", "toolu_5"] {
        let outcome = rig.wait_outcome(id).await;
        assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW), "{id}");
    }

    let writes = rig.writes(RUN);
    assert_eq!(writes.len(), 5, "one answer each: {writes:?}");
    for allowed in ["cli-1", "cli-3"] {
        let (_, response) = writes.iter().find(|(id, _)| id == allowed).unwrap();
        assert_eq!(response["behavior"], "allow", "{allowed}: {response}");
    }
    assert_policy_deny(&writes, "cli-2", DenyWhy::CommandNotAllowed);
    assert_policy_deny(&writes, "cli-4", DenyWhy::Expansion);
    assert_policy_deny(&writes, "cli-5", DenyWhy::Redirect);
    assert_eq!(
        rig.denials.total(),
        3,
        "three denials, the allowed calls not counted"
    );
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
}

#[tokio::test(start_paused = true)]
async fn a_subagent_s_bash_calls_are_judged_by_the_policy_and_its_denials_counted() {
    // A subagent runs inside the run's CLI process: its requests arrive on the
    // run's tag carrying an `agent_id`, and are judged and counted the same.
    let rig = Rig::new(true, &[]);
    let from_subagent = |tool_use_id: &str, command: &str| {
        let mut req = bash_request(tool_use_id, command);
        req["agent_id"] = json!("agent-sub-1");
        req
    };

    rig.submit(
        RUN,
        "cli-1",
        from_subagent("toolu_s1", "gh pr diff 1 --repo o/r"),
    );
    rig.submit(
        RUN,
        "cli-2",
        from_subagent("toolu_s2", "gh pr review 1 --approve"),
    );
    for id in ["toolu_s1", "toolu_s2"] {
        let outcome = rig.wait_outcome(id).await;
        assert_eq!(outcome_window(&outcome), Some(POLICY_WINDOW), "{id}");
    }

    let writes = rig.writes(RUN);
    let (_, allowed) = writes.iter().find(|(id, _)| id == "cli-1").unwrap();
    assert_eq!(allowed["behavior"], "allow", "{allowed}");
    assert_policy_deny(&writes, "cli-2", DenyWhy::CommandNotAllowed);
    assert_eq!(rig.denials.total(), 1, "the subagent's denial is counted");
    assert_eq!(rig.presenter.asked(RUN), 0);
    assert_eq!(held_broadcasts(&rig.events(), RUN), 0);
}

// ── every other tag: the normal path, unchanged ───────────────────────────────

#[tokio::test(start_paused = true)]
async fn the_same_request_from_another_tag_is_not_judged_by_the_run_policy() {
    // Nobody can be asked: the normal ending is approval_unavailable.
    let rig = Rig::new(false, &["perri", "t1"]);

    for tag in ["perri", "t1"] {
        let id = format!("toolu_{tag}");
        rig.submit(
            tag,
            &format!("cli-{tag}"),
            bash_request(&id, "gh pr review 1 --approve"),
        );
        let outcome = rig.wait_outcome(&id).await;

        assert_eq!(outcome_name(&outcome), "approval_unavailable", "{tag}");
        assert_ne!(outcome_window(&outcome), Some(POLICY_WINDOW), "{tag}");
        assert_eq!(
            rig.writes(tag),
            [(
                format!("cli-{tag}"),
                json!({ "behavior": "deny", "message": APPROVAL_UNAVAILABLE_MESSAGE })
            )],
            "{tag}"
        );
        for why in DenyWhy::ALL {
            assert!(
                !rig.writes(tag)[0]
                    .1
                    .to_string()
                    .contains(&deny_message(*why)),
                "{tag} is not told the run policy's words"
            );
        }
    }
    assert_eq!(
        rig.denials.total(),
        0,
        "another tag's denials are not the run's"
    );
    assert!(rig.writes(RUN).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_allowed_looking_request_from_another_tag_is_not_auto_allowed() {
    let rig = Rig::new(false, &["perri"]);

    rig.submit(
        "perri",
        "cli-p",
        bash_request("toolu_p", "gh pr view 1 --repo o/r"),
    );
    let outcome = rig.wait_outcome("toolu_p").await;

    assert_eq!(outcome_name(&outcome), "approval_unavailable");
    assert_ne!(outcome_window(&outcome), Some(POLICY_WINDOW));
    let writes = rig.writes("perri");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1["behavior"], "deny", "{:?}", writes[0].1);
}

#[tokio::test(start_paused = true)]
async fn the_same_request_from_perri_s_own_session_is_held_for_the_presenter_as_today() {
    let rig = Rig::new(true, &["perri"]);

    rig.submit(
        "perri",
        "cli-p",
        bash_request("toolu_p", "gh pr review 1 --approve"),
    );
    rig.barrier().await;

    assert_eq!(
        rig.presenter.asked("perri"),
        1,
        "the presenter was consulted"
    );
    assert!(
        rig.writes("perri").is_empty(),
        "held for a human, not answered: {:?}",
        rig.writes("perri")
    );
    assert!(rig.outcomes("toolu_p").is_empty(), "still pending");
    let events = rig.events();
    assert!(
        events
            .iter()
            .any(|m| matches!(m, ServerMsg::ApprovalRequest { tag, .. } if tag == "perri")),
        "a card was broadcast for the held request"
    );
    assert_eq!(rig.denials.total(), 0);
}

// ── the guard still runs first ────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn the_guard_still_blocks_a_production_shell_from_the_run_before_the_policy() {
    let rig = Rig::new(true, &[]);

    rig.submit(
        RUN,
        "cli-g",
        bash_request("toolu_guard", "ecs_connect production portal web"),
    );
    let outcome = rig.wait_outcome("toolu_guard").await;

    assert_eq!(outcome_name(&outcome), "guard_blocked");
    assert_ne!(outcome_window(&outcome), Some(POLICY_WINDOW));
    assert_eq!(
        rig.writes(RUN),
        [(
            "cli-g".to_owned(),
            json!({ "behavior": "deny", "message": GUARD_MESSAGE })
        )]
    );
    assert_eq!(rig.presenter.asked(RUN), 0);
}

// ── never a focus ─────────────────────────────────────────────────────────────

#[test]
fn the_run_session_is_a_builtin_focus_never_listed_or_attachable_on_a_device() {
    use nostromo::ipc::peer::is_builtin_focus;
    assert!(is_builtin_focus("perri-run", ""));
    assert!(is_builtin_focus("perri-run", "perri"));
    assert!(
        is_builtin_focus("perri-run", "cody"),
        "the tag alone makes it built in"
    );
    assert!(
        is_builtin_focus("Perri-Run", ""),
        "case-insensitive like the others"
    );
}
