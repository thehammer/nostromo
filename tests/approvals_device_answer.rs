//! A device answers only an `AskUserQuestion` (Act slice 3), at the broker.
//!
//! An Act device may answer a session's own multiple-choice question; it can never
//! answer a tool-permission prompt. The one way from a device to an `allow` is
//! `ApprovalBroker::answer_questions_from_device`, which builds the answers allow itself
//! (a device never names a decision kind). These tests pin, from outside the broker:
//!
//! * the answer: one single-select question, one label from its own options; the CLI is
//!   written exactly one allow with that label; the audit names the device; the
//!   `approval_resolved` broadcast says `by_device`, not `by_window`;
//! * every refusal: a held non-question (T-INV-3), a multi-question or multi-select
//!   request, a label or question text that does not fit, free text, another focus, no
//!   such request; each leaves the request held and writes nothing;
//! * first answer wins between the Mac and a device, in both orders, and between devices;
//! * the recent-endings ring (last 32 per focus) and the held-for-tag view an attach reads;
//! * the stall's tool and target: the tool, and only the first word of a command.
//!
//! Broker time: paused tokio time; the broker's worker is a plain thread, so effects are
//! polled for in real time with a cap.

#![allow(dead_code)]

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use nostromo::approvals::audit::{AuditFilter, AuditLog, Entry, Event};
use nostromo::approvals::broker::{
    stall_subject, AnswerResult, ApprovalBroker, ApprovalPresenters, BrokerParts,
    DeviceAnswerResult, DeviceApprove, DeviceApproveResult, DeviceDecision, Incoming, SessionInfo,
    SessionSink, APPROVAL_TIMEOUT,
};
use nostromo::approvals::device::{card_for, DenyOnly, DeviceApprovalCardWire};
use nostromo::approvals::guard::{PaneInfo, PaneProbe, ProbeError, TmuxSocket};
use nostromo::approvals::request::{AskRule, SettingsSource};
use nostromo::approvals::wire::{
    ApprovalDecision, ApprovalRequestWire, DecisionKind, QuestionAnswer,
};
use nostromo::ipc::devices::DeviceKind;
use nostromo::ipc::protocol::ServerMsg;
use serde_json::{json, Value};
use tokio::sync::broadcast;

// ── builders ──────────────────────────────────────────────────────────────────

const Q: &str = "Which database should we use?";
const DEVICE: &str = "Rivera iPhone";

fn choice(question: &str, labels: &[&str], multi: bool) -> Value {
    json!({
        "question": question,
        "header": "H",
        "multiSelect": multi,
        "options": labels.iter().map(|l| json!({ "label": l, "description": format!("about {l}") })).collect::<Vec<_>>(),
    })
}

fn input_with(questions: Vec<Value>) -> Value {
    json!({ "questions": questions })
}

/// The one single-select question a device may answer: Postgres or SQLite.
fn single_input() -> Value {
    input_with(vec![choice(Q, &["Postgres", "SQLite"], false)])
}

fn qa(question: &str, selected: &[&str], other: Option<&str>) -> QuestionAnswer {
    QuestionAnswer {
        question: question.to_owned(),
        selected: selected.iter().map(|s| (*s).to_owned()).collect(),
        other: other.map(str::to_owned),
    }
}

fn pick(label: &str) -> Vec<QuestionAnswer> {
    vec![qa(Q, &[label], None)]
}

fn answer_questions(answers: Vec<QuestionAnswer>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::AnswerQuestions,
        note: None,
        answers: Some(answers),
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

/// What the CLI is told for `pick("SQLite")` on `single_input()`.
fn expected_allow_sqlite() -> Value {
    let mut input = single_input();
    input
        .as_object_mut()
        .unwrap()
        .insert("answers".into(), json!({ Q: "SQLite" }));
    json!({ "behavior": "allow", "updatedInput": input })
}

fn write_request(tool_use_id: &str, path: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "Write",
        "display_name": "Write",
        "input": { "file_path": path, "content": "x" },
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    })
}

fn mcp_request(tool_use_id: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "mcp__slack__send_message",
        "display_name": "slack - send_message (MCP)",
        "input": { "channel": "#general", "text": "hello team" },
        "description": "Send a message to #general",
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
        "mcp_server": "slack",
    })
}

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

struct NoTmux;

impl PaneProbe for NoTmux {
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

// ── the rig ───────────────────────────────────────────────────────────────────

const T: &str = "focus-1";
const UNGUARDED: &str = "unguarded";
const BARRIER: &str = "barrier";

struct Rig {
    broker: ApprovalBroker,
    sink: Arc<FakeSink>,
    frames: broadcast::Receiver<ServerMsg>,
    _dir: tempfile::TempDir,
    generation: u64,
    barrier_generation: u64,
    barriers: AtomicUsize,
}

fn session(tag: &str, guarded: bool) -> SessionInfo {
    SessionInfo {
        tag: tag.into(),
        agent: "cody".into(),
        session_id: Some(format!("sid-{tag}")),
        cwd: Some(PathBuf::from("/work/proj")),
        guarded,
    }
}

/// A `can_use_tool` request for the `AskUserQuestion` tool, as the fixture's CLI sends it.
fn ask_request(tool_use_id: &str, input: Value) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "AskUserQuestion",
        "display_name": "AskUserQuestion",
        "input": input,
        "decision_reason_type": "other",
        "tool_use_id": tool_use_id,
        "requires_user_interaction": true,
    })
}

/// A `can_use_tool` request the guard lets through.
fn bash_request(tool_use_id: &str, command: &str) -> Value {
    json!({
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "display_name": "Bash",
        "input": { "command": command, "description": "d" },
        "description": "d",
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    })
}

fn allow_once() -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::AllowOnce,
        note: None,
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

fn deny(note: Option<&str>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::Deny,
        note: note.map(str::to_owned),
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

fn deny_and_stop(note: Option<&str>) -> ApprovalDecision {
    ApprovalDecision {
        kind: DecisionKind::DenyAndStop,
        note: note.map(str::to_owned),
        answers: None,
        candidate_id: None,
        rule_text: None,
        scope: None,
    }
}

fn deny_body(message: &str) -> Value {
    json!({ "behavior": "deny", "message": message })
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let presenters = ApprovalPresenters::default();
        let broker = ApprovalBroker::new(
            AuditLog::open(dir.path()).unwrap(),
            BrokerParts {
                presenter: Arc::new(presenters.clone()),
                presenters: presenters.clone(),
                probe: Arc::new(|| Box::new(NoTmux)),
                settings: Arc::new(NoRules),
                timeout: APPROVAL_TIMEOUT,
            },
        );
        let (tx, frames) = broadcast::channel(4096);
        broker.configure_broadcast(tx);
        let sink = FakeSink::new();
        let generation = broker.register_session(session(T, true), sink.clone());
        broker.register_session(session(UNGUARDED, false), FakeSink::new());
        let barrier_generation = broker.register_session(session(BARRIER, false), FakeSink::new());
        Self {
            broker,
            sink,
            frames,
            _dir: dir,
            generation,
            barrier_generation,
            barriers: AtomicUsize::new(0),
        }
    }

    fn submit_value(&self, tag: &str, generation: u64, tool_use_id: &str, value: Value) {
        let accepted = self.broker.submit(Incoming::Request {
            tag: tag.into(),
            generation,
            cli_request_id: format!("cli-{tool_use_id}"),
            value,
        });
        assert!(
            accepted.is_ok(),
            "the broker takes a request without waiting"
        );
    }

    /// Submit `value` as a request of the guarded session and wait until the broker holds it.
    async fn hold_value(&self, tool_use_id: &str, value: Value) -> ApprovalRequestWire {
        self.submit_value(T, self.generation, tool_use_id, value);
        wait_until(&format!("{tool_use_id} to be held"), || {
            self.broker
                .snapshot()
                .into_iter()
                .find(|w| w.tool_use_id == tool_use_id)
        })
        .await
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

    fn refusals_for(&self, request_id: &str) -> Vec<Entry> {
        self.entries()
            .into_iter()
            .filter(|e| {
                matches!(e.event, Event::Refusal { .. })
                    && e.request_id.as_deref() == Some(request_id)
            })
            .collect()
    }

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
        self.submit_value(
            BARRIER,
            self.barrier_generation,
            &id,
            bash_request(&id, "ls"),
        );
        self.wait_outcome(&id).await;
    }

    /// Every frame broadcast since the last call.
    fn frames(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        loop {
            match self.frames.try_recv() {
                Ok(m) => out.push(m),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => return out,
            }
        }
    }

    /// Frames until one satisfies `want` (the outcome is logged just before its frame goes out).
    async fn frames_until(
        &mut self,
        what: &str,
        want: impl Fn(&ServerMsg) -> bool,
    ) -> Vec<ServerMsg> {
        let start = Instant::now();
        let mut all = Vec::new();
        loop {
            all.extend(self.frames());
            if all.iter().any(&want) {
                return all;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no frame for {what}: {all:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
            tokio::task::yield_now().await;
        }
    }

    fn writes(&self) -> Vec<(String, Value)> {
        self.sink.writes()
    }
}

fn everything() -> Range<DateTime<Utc>> {
    Utc::now() - ChronoDuration::days(2)..Utc::now() + ChronoDuration::days(2)
}

/// Real-time polling that never parks the (paused) runtime, so the clock stays where the test put it.
async fn wait_until<R>(what: &str, mut ready: impl FnMut() -> Option<R>) -> R {
    let start = Instant::now();
    loop {
        if let Some(v) = ready() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out (real time) waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
}

/// Give spawned tasks and the blocking pool a moment of real time, without parking the runtime.
async fn settle() {
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
}

fn outcome_name(e: &Entry) -> &str {
    match &e.event {
        Event::Outcome { outcome, .. } => outcome,
        other => panic!("not an outcome: {other:?}"),
    }
}

fn refusal_code(e: &Entry) -> &str {
    match &e.event {
        Event::Refusal { refusal_code, .. } => refusal_code,
        other => panic!("not a refusal: {other:?}"),
    }
}

fn applied(outcome: &str) -> AnswerResult {
    AnswerResult::Applied {
        outcome: outcome.to_owned(),
    }
}

fn already(outcome: &str) -> AnswerResult {
    AnswerResult::AlreadyResolved {
        outcome: outcome.to_owned(),
    }
}

fn operator_app() -> Value {
    json!({ "trust": "operator_app" })
}

fn device_applied(outcome: &str) -> DeviceAnswerResult {
    DeviceAnswerResult::Applied {
        outcome: outcome.to_owned(),
    }
}

impl Rig {
    /// Hold `value` as a request of the guarded session `T`, and its wire.
    async fn hold(&self, tool_use_id: &str, value: Value) -> ApprovalRequestWire {
        self.hold_value(tool_use_id, value).await
    }

    async fn hold_question(&self, tool_use_id: &str, input: Value) -> ApprovalRequestWire {
        self.hold(tool_use_id, ask_request(tool_use_id, input))
            .await
    }

    async fn hold_command(&self, tool_use_id: &str, command: &str) -> ApprovalRequestWire {
        self.hold(tool_use_id, bash_request(tool_use_id, command))
            .await
    }

    /// Is the request still held (the Mac could still answer it)?
    fn is_held(&self, tool_use_id: &str) -> bool {
        self.broker
            .held_for_tag(T)
            .iter()
            .any(|w| w.tool_use_id == tool_use_id)
    }

    fn device(&self, tool_use_id: &str, answers: Vec<QuestionAnswer>) -> DeviceAnswerResult {
        self.broker
            .answer_questions_from_device(T, tool_use_id, answers, DEVICE)
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A device's answer
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn a_device_answer_to_a_held_question_writes_one_allow_with_the_chosen_label() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;

    let result = rig.device("toolu_q", pick("SQLite"));

    assert_eq!(result, device_applied("answered"));
    let writes = rig.writes();
    assert_eq!(
        writes.len(),
        1,
        "exactly one allow reaches the CLI: {writes:?}"
    );
    assert_eq!(writes[0].0, "cli-toolu_q");
    assert_eq!(writes[0].1, expected_allow_sqlite());
    assert!(!rig.is_held("toolu_q"), "no longer held");
}

#[tokio::test(start_paused = true)]
async fn a_device_answer_is_audited_by_the_device_and_broadcast_as_by_device() {
    let mut rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;
    rig.frames();

    rig.device("toolu_q", pick("Postgres"));

    let outcome = rig.wait_outcome("toolu_q").await;
    let Event::Outcome {
        outcome: name,
        by_window,
        ..
    } = &outcome.event
    else {
        unreachable!()
    };
    assert_eq!(name, "answered");
    assert_eq!(by_window.as_deref(), Some("device:Rivera iPhone"));
    assert_eq!(rig.outcomes("toolu_q").len(), 1);
    let frames = rig
        .frames_until("approval_resolved", |m| {
            matches!(m, ServerMsg::ApprovalResolved { .. })
        })
        .await;
    let resolved: Vec<_> = frames
        .iter()
        .filter_map(|m| match m {
            ServerMsg::ApprovalResolved {
                request_id,
                outcome,
                by_window,
                by_device,
                ..
            } => Some((request_id, outcome, by_window, by_device)),
            _ => None,
        })
        .collect();
    assert_eq!(resolved.len(), 1, "{frames:?}");
    assert_eq!(resolved[0].0, &wire.request_id);
    assert_eq!(resolved[0].1, "answered");
    assert_eq!(resolved[0].2, &None, "not a Mac window");
    assert_eq!(resolved[0].3.as_deref(), Some(DEVICE));
}

#[tokio::test(start_paused = true)]
async fn the_mac_answering_still_broadcasts_its_window_and_no_device() {
    let mut rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;
    rig.frames();

    rig.broker.answer(
        &wire.request_id,
        &answer_questions(pick("SQLite")),
        "win-7",
        "app",
    );

    let frames = rig
        .frames_until("approval_resolved", |m| {
            matches!(m, ServerMsg::ApprovalResolved { .. })
        })
        .await;
    assert!(
        frames.iter().any(
            |m| matches!(m, ServerMsg::ApprovalResolved { by_window, by_device, .. }
            if by_window.as_deref() == Some("win-7") && by_device.is_none())
        ),
        "{frames:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_answer_is_remembered_with_who_and_what_for_a_later_attach() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;

    rig.device("toolu_q", pick("SQLite"));

    let ended = rig.broker.recent_endings(T);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].request_id, wire.request_id);
    assert_eq!(ended[0].tool_use_id.as_deref(), Some("toolu_q"));
    assert_eq!(ended[0].tool_name, "AskUserQuestion");
    assert!(ended[0].question);
    assert_eq!(ended[0].outcome, "answered");
    assert_eq!(ended[0].by.as_deref(), Some(DEVICE));
    assert_eq!(ended[0].choice.as_deref(), Some("SQLite"));
}

#[tokio::test(start_paused = true)]
async fn the_mac_answer_is_remembered_with_no_device_and_its_choice() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;

    rig.broker.answer(
        &wire.request_id,
        &answer_questions(pick("Postgres")),
        "w",
        "app",
    );

    let ended = rig.broker.recent_endings(T);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].outcome, "answered");
    assert_eq!(ended[0].by, None, "None means the Mac");
    assert_eq!(ended[0].choice.as_deref(), Some("Postgres"));
}

// ═════════════════════════════════════════════════════════════════════════════
// T-INV-3: a device can only answer an AskUserQuestion
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn a_device_cannot_answer_a_held_bash_request_and_it_stays_held() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_bash", "rm -rf /tmp/x").await;

    for answers in [
        pick("Allow once"),
        pick("SQLite"),
        vec![],
        vec![qa("rm -rf /tmp/x", &["allow"], None)],
    ] {
        assert_eq!(
            rig.device("toolu_bash", answers),
            DeviceAnswerResult::NotAQuestion
        );
    }

    assert!(rig.is_held("toolu_bash"), "still held for the Mac");
    rig.barrier().await;
    assert!(rig.writes().is_empty(), "nothing reached the CLI");
    assert!(rig.outcomes("toolu_bash").is_empty());
}

#[tokio::test(start_paused = true)]
async fn no_tool_other_than_ask_user_question_can_be_allowed_by_a_device() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_bash", "git push --force origin main")
        .await;
    rig.hold(
        "toolu_write",
        write_request("toolu_write", "/work/proj/src/lib.rs"),
    )
    .await;
    rig.hold("toolu_mcp", mcp_request("toolu_mcp")).await;
    rig.hold(
        "toolu_plan",
        json!({
            "subtype": "can_use_tool",
            "tool_name": "ExitPlanMode",
            "display_name": "ExitPlanMode",
            "input": { "plan": "do it" },
            "decision_reason_type": "other",
            "tool_use_id": "toolu_plan",
            "requires_user_interaction": true,
        }),
    )
    .await;

    for id in ["toolu_bash", "toolu_write", "toolu_mcp", "toolu_plan"] {
        for answers in [
            pick("Yes"),
            pick("Allow once"),
            vec![qa(Q, &["SQLite"], None)],
        ] {
            assert_eq!(
                rig.device(id, answers),
                DeviceAnswerResult::NotAQuestion,
                "{id}"
            );
        }
        assert!(rig.is_held(id), "{id} is still held");
    }
    rig.barrier().await;
    assert!(
        rig.writes().is_empty(),
        "no allow was ever written: {:?}",
        rig.writes()
    );
    assert!(rig.outcomes("toolu_bash").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_device_answer_never_creates_a_rule_for_a_later_request() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;
    rig.device("toolu_q", pick("SQLite"));

    // A later question is still held for a human, not auto-answered.
    rig.hold_question("toolu_q2", single_input()).await;
    rig.hold_command("toolu_bash", "ls").await;

    assert!(rig.is_held("toolu_q2"));
    assert!(rig.is_held("toolu_bash"));
    assert_eq!(rig.writes().len(), 1, "only the first answer was written");
}

// ═════════════════════════════════════════════════════════════════════════════
// Questions a device may not answer, and answers that do not fit
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn a_request_with_two_questions_is_not_device_answerable_and_stays_held() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question(
        "toolu_two",
        input_with(vec![
            choice(Q, &["Postgres", "SQLite"], false),
            choice("Which cache?", &["Redis", "None"], false),
        ]),
    )
    .await;

    assert_eq!(
        rig.device("toolu_two", pick("SQLite")),
        DeviceAnswerResult::NotAnswerable
    );

    assert!(rig.is_held("toolu_two"));
    rig.barrier().await;
    assert!(rig.writes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_multi_select_question_is_not_device_answerable_and_stays_held() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question(
        "toolu_multi",
        input_with(vec![choice(Q, &["Postgres", "SQLite", "MySQL"], true)]),
    )
    .await;

    assert_eq!(
        rig.device("toolu_multi", pick("SQLite")),
        DeviceAnswerResult::NotAnswerable
    );

    assert!(rig.is_held("toolu_multi"));
    rig.barrier().await;
    assert!(rig.writes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_does_not_fit_the_question_is_refused_and_the_request_stays_held() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;

    let bad: Vec<(&str, Vec<QuestionAnswer>)> = vec![
        ("a label that is not an option", pick("MySQL")),
        ("a label that only looks like one", pick("sqlite")),
        ("an invented permission label", pick("Allow once")),
        (
            "free text instead of an option",
            vec![qa(Q, &[], Some("Mongo"))],
        ),
        (
            "free text beside an option",
            vec![qa(Q, &["SQLite"], Some("and Mongo"))],
        ),
        (
            "another question's text",
            vec![qa("Which cache?", &["SQLite"], None)],
        ),
        (
            "two options at once",
            vec![qa(Q, &["Postgres", "SQLite"], None)],
        ),
        ("no option at all", vec![qa(Q, &[], None)]),
        ("no answers", vec![]),
        (
            "an answer to a second question",
            vec![
                qa(Q, &["SQLite"], None),
                qa("Which cache?", &["Redis"], None),
            ],
        ),
    ];
    for (what, answers) in bad {
        assert_eq!(
            rig.device("toolu_q", answers),
            DeviceAnswerResult::InvalidAnswer,
            "{what}"
        );
        assert!(rig.is_held("toolu_q"), "{what}: still held");
    }
    rig.barrier().await;
    assert!(rig.writes().is_empty(), "{:?}", rig.writes());

    // And the right answer still works afterwards.
    assert_eq!(
        rig.device("toolu_q", pick("SQLite")),
        device_applied("answered")
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_held_for_another_focus_is_not_answered_from_this_one() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;

    let result =
        rig.broker
            .answer_questions_from_device(UNGUARDED, "toolu_q", pick("SQLite"), DEVICE);

    assert_eq!(result, DeviceAnswerResult::WrongTag);
    assert!(rig.is_held("toolu_q"));
    rig.barrier().await;
    assert!(rig.writes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_a_request_nobody_holds_is_not_found() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");

    assert_eq!(
        rig.device("toolu_nothing", pick("SQLite")),
        DeviceAnswerResult::NotFound
    );
    assert!(rig.writes().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// First answer wins
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn when_the_mac_answers_first_the_device_is_told_who_and_what() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;
    assert_eq!(
        rig.broker.answer(
            &wire.request_id,
            &answer_questions(pick("Postgres")),
            "w",
            "app"
        ),
        AnswerResult::Applied {
            outcome: "answered".into()
        }
    );

    let late = rig.device("toolu_q", pick("SQLite"));

    assert_eq!(
        late,
        DeviceAnswerResult::AlreadyAnswered {
            by: None,
            choice: Some("Postgres".into())
        },
        "None is the Mac; the choice is the Mac's"
    );
    assert_eq!(rig.writes().len(), 1, "only the Mac's answer was written");
    assert_eq!(rig.writes()[0].1["updatedInput"]["answers"][Q], "Postgres");
}

#[tokio::test(start_paused = true)]
async fn when_a_device_answers_first_the_mac_is_told_it_was_already_answered() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;
    assert_eq!(
        rig.device("toolu_q", pick("SQLite")),
        device_applied("answered")
    );

    let late = rig.broker.answer(
        &wire.request_id,
        &answer_questions(pick("Postgres")),
        "w",
        "app",
    );

    assert_eq!(
        late,
        AnswerResult::AlreadyResolved {
            outcome: "answered".into()
        }
    );
    assert_eq!(
        rig.broker.answer(&wire.request_id, &deny(None), "w", "app"),
        AnswerResult::AlreadyResolved {
            outcome: "answered".into()
        }
    );
    assert_eq!(rig.writes().len(), 1);
    assert_eq!(rig.writes()[0].1, expected_allow_sqlite());
}

#[tokio::test(start_paused = true)]
async fn when_one_device_answers_first_a_second_is_told_which_device_and_what() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;
    assert_eq!(
        rig.device("toolu_q", pick("SQLite")),
        device_applied("answered")
    );

    let late =
        rig.broker
            .answer_questions_from_device(T, "toolu_q", pick("Postgres"), "Okafor iPad");

    assert_eq!(
        late,
        DeviceAnswerResult::AlreadyAnswered {
            by: Some(DEVICE.into()),
            choice: Some("SQLite".into())
        }
    );
    assert_eq!(rig.writes().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_device_answer_after_the_mac_denied_is_told_how_it_ended() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let wire = rig.hold_question("toolu_q", single_input()).await;
    rig.broker.answer(&wire.request_id, &deny(None), "w", "app");

    let late = rig.device("toolu_q", pick("SQLite"));

    assert_eq!(
        late,
        DeviceAnswerResult::Ended {
            outcome: "denied".into()
        }
    );
    assert!(
        rig.writes().iter().all(|(_, v)| v["behavior"] != "allow"),
        "no allow was written: {:?}",
        rig.writes()
    );
}

#[tokio::test(start_paused = true)]
async fn two_devices_racing_get_exactly_one_answer_through() {
    let rig = Arc::new(Rig::new());
    rig.broker.presenter_connected("app");
    rig.hold_question("toolu_q", single_input()).await;
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let handles: Vec<_> = ["SQLite", "Postgres"]
        .into_iter()
        .enumerate()
        .map(|(i, label)| {
            let (rig, barrier) = (Arc::clone(&rig), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                rig.broker.answer_questions_from_device(
                    T,
                    "toolu_q",
                    pick(label),
                    &format!("device-{i}"),
                )
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, DeviceAnswerResult::Applied { .. }))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, DeviceAnswerResult::AlreadyAnswered { .. }))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(rig.writes().len(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// The recent-endings ring and the held view
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn the_last_thirty_two_endings_of_a_focus_are_kept_oldest_first() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");

    for i in 0..40 {
        let id = format!("toolu_{i}");
        let wire = rig.hold_command(&id, &format!("echo {i}")).await;
        rig.broker.answer(&wire.request_id, &deny(None), "w", "app");
        rig.wait_outcome(&id).await;
    }

    let ended = rig.broker.recent_endings(T);
    assert_eq!(ended.len(), 32, "the ring is bounded");
    assert_eq!(
        ended[0].tool_use_id.as_deref(),
        Some("toolu_8"),
        "the oldest 8 fell out"
    );
    assert_eq!(ended[31].tool_use_id.as_deref(), Some("toolu_39"));
    assert!(ended.iter().all(|e| e.outcome == "denied"));
    assert!(!ended[0].question, "a Bash prompt is not a question");
    assert!(
        rig.broker.recent_endings(UNGUARDED).is_empty(),
        "the ring is per focus"
    );
}

#[tokio::test(start_paused = true)]
async fn a_focus_with_no_endings_has_none() {
    let rig = Rig::new();
    assert!(rig.broker.recent_endings(T).is_empty());
    assert!(rig.broker.recent_endings("nonesuch").is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_held_view_lists_one_focuss_requests_oldest_first_and_ends_nothing() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_a", "ls").await;
    std::thread::sleep(Duration::from_millis(5));
    rig.hold_question("toolu_b", single_input()).await;
    std::thread::sleep(Duration::from_millis(5));
    rig.hold_command("toolu_c", "pwd").await;

    let held = rig.broker.held_for_tag(T);
    let again = rig.broker.held_for_tag(T);

    let ids: Vec<&str> = held.iter().map(|w| w.tool_use_id.as_str()).collect();
    assert_eq!(ids, ["toolu_a", "toolu_b", "toolu_c"]);
    assert_eq!(held, again, "reading it changes nothing");
    assert!(rig.broker.held_for_tag(UNGUARDED).is_empty());
    assert!(rig.broker.recent_endings(T).is_empty(), "and ends nothing");
    assert!(rig.writes().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// What a stall card names
// ═════════════════════════════════════════════════════════════════════════════

/// The stall subject of a held Bash request for `command`.
async fn subject_of_command(rig: &Rig, n: usize, command: &str) -> (String, String) {
    let wire = rig.hold_command(&format!("toolu_s{n}"), command).await;
    stall_subject(&wire)
}

#[tokio::test(start_paused = true)]
async fn a_bash_stall_names_the_tool_and_only_the_first_word_of_the_command() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");

    let (tool, target) = subject_of_command(&rig, 0, "git push --force origin main").await;

    assert_eq!((tool.as_str(), target.as_str()), ("Bash", "git"));
}

#[tokio::test(start_paused = true)]
async fn a_leading_assignment_is_skipped_so_its_secret_never_appears() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let secret = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";

    let cases = [
        format!("GITHUB_TOKEN={secret} git push"),
        format!("A=1 GITHUB_TOKEN={secret} B=2 git push origin main"),
        format!("GITHUB_TOKEN={secret}"),
        format!("git push https://user:{secret}@github.com/x/y.git"),
    ];
    let expected = ["git", "git", "", "git"];
    for (i, (command, want)) in cases.iter().zip(expected).enumerate() {
        let (_, target) = subject_of_command(&rig, i, command).await;
        assert_eq!(target, want, "{command}");
        assert!(!target.contains(secret), "{command}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_quoted_assignment_with_spaces_does_not_leak_its_tail() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");

    let (_, target) =
        subject_of_command(&rig, 0, "API_KEY='sk-live part-two-of-the-secret' git push").await;

    assert!(
        !target.contains("secret") && !target.contains("part-two"),
        "the assignment's value ended up in the target: {target:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_file_tool_stall_names_the_path_and_an_mcp_tool_names_server_and_tool() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let write = rig
        .hold("toolu_w", write_request("toolu_w", "/work/proj/src/lib.rs"))
        .await;
    let mcp = rig.hold("toolu_m", mcp_request("toolu_m")).await;

    assert_eq!(
        stall_subject(&write),
        ("Write".to_owned(), "/work/proj/src/lib.rs".to_owned())
    );
    let (tool, target) = stall_subject(&mcp);
    assert_eq!(tool, "slack - send_message (MCP)");
    assert_eq!(target, "slack:send_message");
}

#[tokio::test(start_paused = true)]
async fn a_stall_tool_name_is_at_most_sixty_four_characters() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    let mut value = bash_request("toolu_long", "ls");
    value["display_name"] = json!("B".repeat(300));
    let wire = rig.hold("toolu_long", value).await;

    let (tool, _) = stall_subject(&wire);

    assert_eq!(tool.chars().count(), 64);
}

// ═════════════════════════════════════════════════════════════════════════════
// T-INV-3 stays true of the code: who may call the Mac's answer
// ═════════════════════════════════════════════════════════════════════════════

/// The Mac's decision path (`ApprovalBroker::answer`, which can allow any tool, and its wrapper
/// `answer_or_refusal`) is entered from exactly one place outside the broker module: the
/// operator-app arm of `ClientMsg::ApprovalAnswer` in `src/ipc/server.rs`.
///
/// How it counts: every `.rs` file under `src/` is read except `src/approvals/broker.rs` itself,
/// files named `*_tests.rs` and files under a `tests` directory. In each, everything from the
/// first `#[cfg(test)]` line on is dropped, as are comment lines. A line that begins with `.`
/// is joined to the line before it (a method chain broken by rustfmt). A caller is then a line
/// holding `.answer_or_refusal(`, or `.answer(` with `broker` or `approvals` in the same
/// (joined) line: `broker.answer(`, `self.approvals().answer(`, `b.answer(` found through
/// `.approvals()`. Other types' `.answer(` (decisions, terminal requests) do not mention either.
#[test]
fn the_brokers_answer_has_exactly_one_caller_outside_the_broker_the_operator_app_arm() {
    let mut callers: Vec<(String, usize, String)> = Vec::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .to_string();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs")
                || rel == "approvals/broker.rs"
                || rel.ends_with("_tests.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut previous = String::new();
            for (n, line) in text.lines().enumerate() {
                let code = line.trim();
                if code.starts_with("#[cfg(test)]") {
                    break;
                }
                if code.starts_with("//") {
                    continue;
                }
                let joined = if code.starts_with('.') {
                    format!("{previous}{code}")
                } else {
                    code.to_owned()
                };
                if joined.contains(".answer_or_refusal(")
                    || (joined.contains(".answer(")
                        && (joined.contains("broker") || joined.contains("approvals")))
                {
                    callers.push((rel.clone(), n + 1, joined.clone()));
                }
                previous = code.to_owned();
            }
        }
    }

    assert_eq!(
        callers.len(),
        1,
        "the broker's answer must be entered from exactly one place: {callers:#?}"
    );
    assert_eq!(callers[0].0, "ipc/server.rs", "{callers:#?}");
    assert!(callers[0].2.contains("answer_or_refusal"), "{callers:#?}");
}

#[test]
fn the_act_executor_names_no_decision_kind_and_never_calls_the_brokers_answer() {
    let executor = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ipc/act/executor.rs"),
    )
    .unwrap();
    let production: String = executor
        .lines()
        .take_while(|l| !l.trim_start().starts_with("#[cfg(test)]"))
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    for forbidden in [
        "DecisionKind",
        "ApprovalDecision",
        "ApprovalBroker",
        "answer_or_refusal",
        "broker.answer(",
    ] {
        assert!(
            !production.contains(forbidden),
            "the executor must not use {forbidden}"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A device's signed Allow once / Deny of a tool-permission prompt: the clock
// ═════════════════════════════════════════════════════════════════════════════

/// The card a device is shown for the request now held as `tool_use_id`.
fn card_of_held(rig: &Rig, tool_use_id: &str) -> DeviceApprovalCardWire {
    let wire = rig
        .broker
        .held_for_tag(T)
        .into_iter()
        .find(|w| w.tool_use_id == tool_use_id)
        .expect("the request is held");
    card_for(DeviceKind::Iphone, &wire)
}

impl Rig {
    /// The device's signed Allow once of `card`, with the signature made at
    /// `signed_at_ms`; `nonce` and `digest` stand in for what the card says.
    fn allow_once_from_device(
        &self,
        card: &DeviceApprovalCardWire,
        signed_at_ms: u64,
        nonce: &str,
        digest: &str,
    ) -> DeviceApproveResult {
        self.broker.answer_from_device(&DeviceApprove {
            tag: T,
            card_id: &card.card_id,
            nonce,
            card_digest: digest,
            signed_at_ms,
            not_before_ms: 0,
            decision: DeviceDecision::AllowOnce,
            device_name: DEVICE,
            device_kind: DeviceKind::Iphone,
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_phone_whose_clock_is_up_to_ten_seconds_behind_the_prompt_is_answered() {
    for behind_ms in [0u64, 9_999, 10_000] {
        let rig = Rig::new();
        rig.broker.presenter_connected("app");
        rig.hold_command("toolu_clock", "ls").await;
        let card = card_of_held(&rig, "toolu_clock");
        let signed = card.created_at_ms - behind_ms;
        assert_eq!(
            rig.allow_once_from_device(&card, signed, &card.nonce, &card.card_digest),
            DeviceApproveResult::Applied {
                outcome: "allowed_once".into()
            },
            "{behind_ms} ms behind"
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_clock").await),
            "allowed_once"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_phone_signing_before_the_prompt_existed_by_more_than_ten_seconds_is_told_clock_skew() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_skew", "ls").await;
    let card = card_of_held(&rig, "toolu_skew");
    for behind_ms in [10_001u64, 11_000, 60_000] {
        assert_eq!(
            rig.allow_once_from_device(
                &card,
                card.created_at_ms - behind_ms,
                &card.nonce,
                &card.card_digest
            ),
            DeviceApproveResult::ClockSkew,
            "{behind_ms} ms behind"
        );
    }
    // Refused, and left for the Mac.
    assert!(rig.is_held("toolu_skew"));
    rig.barrier().await;
    assert!(rig.writes().is_empty(), "nothing reached the CLI");
    assert!(rig.outcomes("toolu_skew").is_empty());
    // The same card, signed by a clock that is right, is answered.
    assert!(matches!(
        rig.allow_once_from_device(&card, card.created_at_ms, &card.nonce, &card.card_digest),
        DeviceApproveResult::Applied { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_wrong_nonce_or_digest_is_request_changed_even_when_the_clock_is_behind_too() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_wrong", "ls").await;
    let card = card_of_held(&rig, "toolu_wrong");
    let behind = card.created_at_ms - 60_000;
    let other_nonce = "AAAAAAAAAAAAAAAAAAAAAA";
    let other_digest = "A".repeat(43);
    assert_ne!(card.nonce, other_nonce);
    for (what, nonce, digest) in [
        ("nonce", other_nonce, card.card_digest.as_str()),
        ("digest", card.nonce.as_str(), other_digest.as_str()),
        ("both", other_nonce, other_digest.as_str()),
        ("an empty nonce", "", card.card_digest.as_str()),
    ] {
        for signed in [behind, card.created_at_ms] {
            assert_eq!(
                rig.allow_once_from_device(&card, signed, nonce, digest),
                DeviceApproveResult::RequestChanged,
                "a wrong {what}, signed at {signed}"
            );
        }
    }
    assert!(rig.is_held("toolu_wrong"));
    rig.barrier().await;
    assert!(rig.writes().is_empty());
}

// The satellite's record of when the gate last opened for the device reaches the
// broker as `not_before_ms`: an Allow signed before it is a changed request (no
// tolerance), a Deny is not held to it, and the clock-skew answer still comes
// first for a phone far behind the prompt.
#[tokio::test(start_paused = true)]
async fn an_allow_signed_before_the_gate_last_opened_is_a_changed_request_and_a_deny_is_not() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_open", "ls").await;
    let card = card_of_held(&rig, "toolu_open");
    let opened = card.created_at_ms + 5_000;
    let answer = |signed_at_ms: u64, decision: DeviceDecision| {
        rig.broker.answer_from_device(&DeviceApprove {
            tag: T,
            card_id: &card.card_id,
            nonce: &card.nonce,
            card_digest: &card.card_digest,
            signed_at_ms,
            not_before_ms: opened,
            decision,
            device_name: DEVICE,
            device_kind: DeviceKind::Iphone,
        })
    };
    // One millisecond before: refused, though inside the 10 s a clock may be behind.
    assert_eq!(
        answer(opened - 1, DeviceDecision::AllowOnce),
        DeviceApproveResult::RequestChanged
    );
    assert!(rig.is_held("toolu_open"));
    // Far behind the prompt itself: still the clock-skew answer.
    assert_eq!(
        answer(card.created_at_ms - 11_000, DeviceDecision::AllowOnce),
        DeviceApproveResult::ClockSkew
    );
    // A Deny signed before it is taken: the safe direction.
    assert!(matches!(
        answer(opened - 1, DeviceDecision::Deny),
        DeviceApproveResult::Applied { .. }
    ));
}

// ═════════════════════════════════════════════════════════════════════════════
// The wrist limit at answer time: the satellite's own check, whatever the
// primary did before it (the primary's gate is the first line, this the last)
// ═════════════════════════════════════════════════════════════════════════════

/// A one-line command of exactly `n` Unicode scalars.
fn one_line_command(n: usize) -> String {
    format!("echo {}", "a".repeat(n - "echo ".len()))
}

impl Rig {
    /// The signed answer of a device of `kind` to the held request `tool_use_id`,
    /// signed just after the prompt, for the card as it stands.
    fn answer_as(
        &self,
        kind: DeviceKind,
        tool_use_id: &str,
        decision: DeviceDecision,
    ) -> DeviceApproveResult {
        let card = card_of_held(self, tool_use_id);
        self.broker.answer_from_device(&DeviceApprove {
            tag: T,
            card_id: &card.card_id,
            nonce: &card.nonce,
            card_digest: &card.card_digest,
            signed_at_ms: card.created_at_ms,
            not_before_ms: 0,
            decision,
            device_name: DEVICE,
            device_kind: kind,
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_watchs_allow_of_a_command_over_a_wrist_line_is_refused_wrist_limit_and_the_request_stays_held(
) {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_wrist_121", &one_line_command(121))
        .await;
    assert_eq!(
        rig.answer_as(
            DeviceKind::Watch,
            "toolu_wrist_121",
            DeviceDecision::AllowOnce
        ),
        DeviceApproveResult::DenyOnly(DenyOnly::WristLimit)
    );
    assert!(rig.is_held("toolu_wrist_121"), "the request is still held");
    rig.barrier().await;
    assert!(rig.writes().is_empty(), "nothing reached the CLI");
    assert!(rig.outcomes("toolu_wrist_121").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_watchs_allow_of_a_command_of_exactly_a_wrist_line_is_taken() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_wrist_120", &one_line_command(120))
        .await;
    assert_eq!(
        rig.answer_as(
            DeviceKind::Watch,
            "toolu_wrist_120",
            DeviceDecision::AllowOnce
        ),
        DeviceApproveResult::Applied {
            outcome: "allowed_once".into()
        }
    );
    assert_eq!(
        outcome_name(&rig.wait_outcome("toolu_wrist_120").await),
        "allowed_once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_watchs_deny_of_a_command_over_a_wrist_line_is_taken() {
    let rig = Rig::new();
    rig.broker.presenter_connected("app");
    rig.hold_command("toolu_wrist_deny", &one_line_command(121))
        .await;
    assert_eq!(
        rig.answer_as(DeviceKind::Watch, "toolu_wrist_deny", DeviceDecision::Deny),
        DeviceApproveResult::Applied {
            outcome: "denied".into()
        }
    );
    assert_eq!(
        outcome_name(&rig.wait_outcome("toolu_wrist_deny").await),
        "denied"
    );
}

#[tokio::test(start_paused = true)]
async fn the_same_121_scalar_command_is_allowed_by_a_phone_or_an_ipad() {
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let rig = Rig::new();
        rig.broker.presenter_connected("app");
        rig.hold_command("toolu_phone_121", &one_line_command(121))
            .await;
        assert_eq!(
            rig.answer_as(kind, "toolu_phone_121", DeviceDecision::AllowOnce),
            DeviceApproveResult::Applied {
                outcome: "allowed_once".into()
            },
            "{kind:?}"
        );
        assert_eq!(
            outcome_name(&rig.wait_outcome("toolu_phone_121").await),
            "allowed_once"
        );
    }
}
