//! The satellite executor's **decide** verb (`device_act_decide`: a device answers
//! an open decision), with a stand-in for the decision registry: the checks that
//! are the executor's own (shape, standing, its own host name in the signature,
//! 60 s on its own clock, the hourly allowance, the one decision gate, the
//! durable `received` record before the registry is asked) and how each answer of
//! the registry becomes what the device is told. The registry's own atomic
//! decision is proved against the real one in `src/ipc/decisions.rs` and
//! `tests/act_decide.rs`.
//!
//! The contract these tests are written from: signed kind `decide`, body
//! `"{request_id}\n{card_digest}\n{answer}"` with the answer `choice:{id}` or
//! `dismiss`; Device activity kind `answered_decision`, result and reason only,
//! never a prompt, a label or a choice id; a refusal after the signature is known
//! to be the accepted device's is final for that (device, action id), exactly as
//! for an approve.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::acceptances::Standing;
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::decide::{DecisionsGate, DeviceDecide, DeviceDecideResult};
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::{ActKind, ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, DeviceDecisionAnswer, ServerMsg};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};

const HOST: &str = "mac-a";
const DEVICE: &str = "dev-1";
const NAME: &str = "Rivera iPhone";
const TAG: &str = "focus-a";
const REQUEST: &str = "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11";
const DIGEST: &str = "ThjzBpiZHBFN2s2luvM4AnCgGv_03fwJWMFiDjaOplw";
const OTHER_DIGEST: &str = "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc";
/// A choice id that must never appear in the Device activity log.
const CHOICE: &str = "ship-it-7731";

fn id(n: u32) -> String {
    format!("{n:08x}-2222-4222-8222-222222222222")
}

fn choice(c: &str) -> DeviceDecisionAnswer {
    DeviceDecisionAnswer::Choice {
        choice_id: c.to_string(),
    }
}

/// What the registry stand-in was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    tag: String,
    request_id: String,
    card_digest: String,
    answer: DeviceDecisionAnswer,
    signed_at_ms: u64,
    device_name: String,
}

struct Target {
    standing: Mutex<HashMap<String, Standing>>,
    gate: Mutex<DecisionsGate>,
    log: Arc<ActivityLog>,
    result: Mutex<DeviceDecideResult>,
    panic_in_decide: Mutex<bool>,
    /// The Device activity log's lines at the moment the registry was asked.
    log_at_decide: Mutex<Vec<Vec<ActivityEntry>>>,
    asked: Mutex<Vec<Asked>>,
    /// How many times a session was written to or stopped.
    sessions_touched: AtomicUsize,
    /// How many messages a session was handed (a `send` verb).
    sent: AtomicUsize,
    /// The key of a device this Mac knows but does not accept now.
    known: Mutex<Option<PublicKey>>,
}

impl ActTarget for Target {
    fn known_key(&self, _device_id: &str) -> Option<PublicKey> {
        self.known.lock().unwrap().clone()
    }
    fn standing(&self, device_id: &str) -> Standing {
        self.standing
            .lock()
            .unwrap()
            .get(device_id)
            .cloned()
            .unwrap_or(Standing::NotAccepted)
    }
    fn device_name(&self, device_id: &str) -> Option<String> {
        match self.standing.lock().unwrap().get(device_id) {
            Some(Standing::Accepted { name, .. }) => Some(name.clone()),
            _ => None,
        }
    }
    fn focus_open(&self, _tag: &str) -> bool {
        true
    }
    fn device_gate(&self, _tag: &str) -> bool {
        true
    }
    fn held_question(&self, _tag: &str, _tool_use_id: &str) -> Option<HeldQuestion> {
        None
    }
    fn answer_held(
        &self,
        _tag: &str,
        _tool_use_id: &str,
        _answers: Vec<crate::approvals::wire::QuestionAnswer>,
        _device_name: &str,
    ) -> DeviceAnswerResult {
        DeviceAnswerResult::NotFound
    }
    fn card(&self, _tag: &str, _turn_id: &str, _block_index: u32) -> Option<CardView> {
        None
    }
    fn focus_label(&self, _tag: &str) -> Option<String> {
        None
    }
    fn decision_gate(&self, _tag: &str, _device_id: &str) -> DecisionsGate {
        *self.gate.lock().unwrap()
    }
    fn decide(&self, req: &DeviceDecide<'_>, _device_id: &str) -> DeviceDecideResult {
        self.log_at_decide.lock().unwrap().push(self.log.load());
        self.asked.lock().unwrap().push(Asked {
            tag: req.tag.to_string(),
            request_id: req.request_id.to_string(),
            card_digest: req.card_digest.to_string(),
            answer: req.answer.clone(),
            signed_at_ms: req.signed_at_ms,
            device_name: req.device_name.to_string(),
        });
        if *self.panic_in_decide.lock().unwrap() {
            panic!("the registry call panicked");
        }
        self.result.lock().unwrap().clone()
    }
    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[crate::ipc::act::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        self.sessions_touched.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        self.sessions_touched.fetch_add(1, Ordering::SeqCst);
        Ok(StopResult::Stopped)
    }
}

fn target(log: &Arc<ActivityLog>, key: &TestKey) -> Arc<Target> {
    Arc::new(Target {
        standing: Mutex::new(HashMap::from([(
            DEVICE.to_string(),
            Standing::Accepted {
                key: key.public(),
                name: NAME.into(),
                kind: DeviceKind::Iphone,
            },
        )])),
        gate: Mutex::new(DecisionsGate::Open),
        log: Arc::clone(log),
        result: Mutex::new(DeviceDecideResult::Applied),
        panic_in_decide: Mutex::new(false),
        log_at_decide: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        sessions_touched: AtomicUsize::new(0),
        sent: AtomicUsize::new(0),
        known: Mutex::new(None),
    })
}

type Answer = (ActState, Option<ActRefusal>, Option<String>, Option<String>);

fn answers_of(replies: &Mutex<Vec<ServerMsg>>) -> Vec<Answer> {
    replies
        .lock()
        .unwrap()
        .iter()
        .map(|m| match m {
            ServerMsg::DeviceActResult {
                state,
                reason,
                by,
                choice,
                ..
            } => (*state, *reason, by.clone(), choice.clone()),
            other => panic!("not a result: {other:?}"),
        })
        .collect()
}

fn refused(reason: ActRefusal) -> Answer {
    (ActState::Refused, Some(reason), None, None)
}

fn received() -> Answer {
    (ActState::Received, None, None, None)
}

fn answered(choice: Option<&str>) -> Answer {
    (
        ActState::Answered,
        None,
        Some(NAME.into()),
        choice.map(str::to_string),
    )
}

/// A running executor over a log file, a target and the replies it gave.
struct Rig {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    dir: tempfile::TempDir,
}

type Started = (
    Arc<ActExecutor>,
    Arc<Target>,
    Arc<ActivityLog>,
    Arc<Mutex<Vec<ServerMsg>>>,
);

fn start(path: &Path, clock: &Arc<ActClock>, key: &TestKey, egress: Egress) -> Started {
    let log = Arc::new(ActivityLog::open(path));
    let target = target(&log, key);
    let (exec, _rx) = ActExecutor::new(
        HOST.into(),
        egress,
        Arc::clone(clock),
        Arc::clone(&log),
        Arc::clone(&target) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    (exec, target, log, replies)
}

fn rig(egress: Egress) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();
    let (exec, target, log, replies) = start(&log_path(&dir), &clock, &key, egress);
    Rig {
        exec,
        target,
        clock,
        log,
        replies,
        key,
        dir,
    }
}

fn log_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("device-activity.jsonl")
}

/// The same daemon after a restart: a new executor over the same log file.
struct Restarted {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
}

impl Rig {
    fn restart(&self) -> Restarted {
        let (exec, target, _log, replies) = start(
            &log_path(&self.dir),
            &self.clock,
            &self.key,
            Egress::Personal,
        );
        Restarted {
            exec,
            target,
            replies,
        }
    }
}

/// A signed decide, written out from the wire contract and not asked of the
/// daemon: the canonical bytes are `nostromo-act/1`, the kind `decide`, the
/// device, the host, the tag, the action id, the signing time and the base64url
/// SHA-256 of `"{request_id}\n{card_digest}\n{answer}"`.
#[derive(Clone)]
struct Draft {
    n: u32,
    created_ms: u64,
    answer: DeviceDecisionAnswer,
    request_id: String,
    digest: String,
    host_signed: String,
    tag_signed: String,
    kind_signed: String,
}

impl Draft {
    fn new(created_ms: u64, n: u32, answer: DeviceDecisionAnswer) -> Self {
        Self {
            n,
            created_ms,
            answer,
            request_id: REQUEST.into(),
            digest: DIGEST.into(),
            host_signed: HOST.into(),
            tag_signed: TAG.into(),
            kind_signed: "decide".into(),
        }
    }

    /// What the device wrote in the body it signed.
    fn signed_answer(&self) -> String {
        match &self.answer {
            DeviceDecisionAnswer::Choice { choice_id } => format!("choice:{choice_id}"),
            DeviceDecisionAnswer::Dismiss => "dismiss".into(),
            DeviceDecisionAnswer::Unknown => "unknown".into(),
        }
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let body = format!(
            "{}\n{}\n{}",
            self.request_id,
            self.digest,
            self.signed_answer()
        );
        let bytes = format!(
            "nostromo-act/1\n{}\n{DEVICE}\n{}\n{}\n{}\n{}\n{}",
            self.kind_signed,
            self.host_signed,
            self.tag_signed,
            id(self.n),
            self.created_ms,
            URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
        )
        .into_bytes();
        self.frame(key.sign(&bytes))
    }

    /// The frame as sent, carrying `sig`. The fields are the draft's own, so a
    /// test that changes one after signing sends a frame its signature does not
    /// cover.
    fn frame(&self, sig: String) -> ClientMsg {
        ClientMsg::DeviceActDecide {
            host: HOST.into(),
            tag: TAG.into(),
            request_id: self.request_id.clone(),
            card_digest: self.digest.clone(),
            answer: self.answer.clone(),
            proof: ActProof {
                action_id: id(self.n),
                created_at_ms: self.created_ms,
                sig,
            },
        }
    }
}

/// A signed send of `text` (the other verb that shares the allowance).
fn signed_send(key: &TestKey, created_ms: u64, n: u32, text: &str) -> ClientMsg {
    let bytes = format!(
        "nostromo-act/1\nsend\n{DEVICE}\n{HOST}\n{TAG}\n{}\n{created_ms}\n{}",
        id(n),
        URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
    )
    .into_bytes();
    ClientMsg::DeviceActSend {
        host: HOST.into(),
        tag: TAG.into(),
        text: text.into(),
        images: vec![],
        proof: ActProof {
            action_id: id(n),
            created_at_ms: created_ms,
            sig: key.sign(&bytes),
        },
    }
}

impl Rig {
    fn draft(&self, n: u32, answer: DeviceDecisionAnswer) -> Draft {
        Draft::new(self.clock.wall_ms(), n, answer)
    }

    fn run(&self, d: &Draft) {
        self.exec.run(DEVICE, &d.sign(&self.key));
    }

    fn answers(&self) -> Vec<Answer> {
        answers_of(&self.replies)
    }

    fn lines(&self) -> Vec<ActivityEntry> {
        self.log.load()
    }

    fn raw_log(&self) -> String {
        std::fs::read_to_string(log_path(&self.dir)).unwrap_or_default()
    }

    /// The registry was never asked.
    fn undecided(&self) -> bool {
        self.target.asked.lock().unwrap().is_empty()
    }

    fn decided(&self) -> usize {
        self.target.asked.lock().unwrap().len()
    }

    /// No session was written to or stopped.
    fn sessions_untouched(&self) -> bool {
        self.target.sessions_touched.load(Ordering::SeqCst) == 0
    }

    fn set_result(&self, r: DeviceDecideResult) {
        *self.target.result.lock().unwrap() = r;
    }

    fn set_gate(&self, g: DecisionsGate) {
        *self.target.gate.lock().unwrap() = g;
    }

    fn set_standing(&self, s: Standing) {
        self.target
            .standing
            .lock()
            .unwrap()
            .insert(DEVICE.into(), s);
    }

    fn accepted_as(&self, kind: DeviceKind) -> Standing {
        Standing::Accepted {
            key: self.key.public(),
            name: NAME.into(),
            kind,
        }
    }

    /// Take `DEVICE` out of the accepted set; this Mac still knows its key.
    fn stop_accepting(&self) -> Standing {
        *self.target.known.lock().unwrap() = Some(self.key.public());
        self.target
            .standing
            .lock()
            .unwrap()
            .insert(DEVICE.into(), Standing::NotAccepted)
            .unwrap()
    }
}

fn decide_lines(lines: &[ActivityEntry]) -> Vec<&ActivityEntry> {
    lines
        .iter()
        .filter(|e| e.kind == ActivityKind::AnsweredDecision)
        .collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// the happy path
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_choice_is_recorded_before_the_registry_is_asked_then_answered_and_logged_without_the_choice() {
    let r = rig(Egress::Personal);
    let d = r.draft(1, choice(CHOICE));
    r.run(&d);

    // The `received` line was on disk when the registry was asked.
    let seen = r.target.log_at_decide.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "the registry was asked once");
    assert!(
        seen[0].iter().any(|e| e.action_id == id(1)
            && e.result == Some(ActState::Received)
            && e.kind == ActivityKind::AnsweredDecision),
        "no received line when the registry was asked: {:?}",
        seen[0]
    );

    // What the registry was asked is what the device signed, plus who it is.
    assert_eq!(
        r.target.asked.lock().unwrap().clone(),
        vec![Asked {
            tag: TAG.into(),
            request_id: REQUEST.into(),
            card_digest: DIGEST.into(),
            answer: choice(CHOICE),
            signed_at_ms: d.created_ms,
            device_name: NAME.into(),
        }]
    );

    // The device is told it was received, then that it answered, with its own pick.
    assert_eq!(r.answers(), vec![received(), answered(Some(CHOICE))]);

    // One answered line, of the decision kind; no choice, digest or request in the log.
    let lines = r.lines();
    assert!(decide_lines(&lines)
        .iter()
        .any(|e| e.result == Some(ActState::Answered) && e.reason.is_none()));
    assert!(r.sessions_untouched());
    let raw = r.raw_log();
    assert!(raw.contains("answered_decision"), "{raw}");
    assert!(!raw.contains(CHOICE), "{raw}");
    assert!(!raw.contains(DIGEST), "{raw}");
}

#[test]
fn a_dismiss_is_answered_with_no_choice() {
    let r = rig(Egress::Personal);
    r.run(&r.draft(2, DeviceDecisionAnswer::Dismiss));
    assert_eq!(r.answers(), vec![received(), answered(None)]);
    assert_eq!(
        r.target.asked.lock().unwrap()[0].answer,
        DeviceDecisionAnswer::Dismiss
    );
    let lines = r.lines();
    assert!(decide_lines(&lines)
        .iter()
        .any(|e| e.result == Some(ActState::Answered)));
    assert!(r.sessions_untouched());
}

#[test]
fn an_ipad_answers_like_an_iphone() {
    let r = rig(Egress::Personal);
    r.set_standing(r.accepted_as(DeviceKind::Ipad));
    r.run(&r.draft(3, choice("b")));
    assert_eq!(r.answers(), vec![received(), answered(Some("b"))]);
}

#[test]
fn a_choice_id_of_one_byte_and_of_two_hundred_bytes_is_taken() {
    for c in ["a".to_string(), "é".repeat(100), "x".repeat(200)] {
        let r = rig(Egress::Personal);
        r.run(&r.draft(4, choice(&c)));
        assert_eq!(
            r.answers(),
            vec![received(), answered(Some(&c))],
            "{} bytes",
            c.len()
        );
    }
}

#[test]
fn a_work_satellite_takes_a_decide_as_a_personal_one_does() {
    let r = rig(Egress::Work);
    r.run(&r.draft(5, choice(CHOICE)));
    assert_eq!(r.answers(), vec![received(), answered(Some(CHOICE))]);
    assert_eq!(r.decided(), 1, "the registry was asked once");
    assert!(r.sessions_untouched());
    assert_eq!(r.exec.work_drops(), 0, "a decide is not a drop");
    // Still no choice and no digest in the log.
    let raw = r.raw_log();
    assert!(raw.contains("answered_decision"), "{raw}");
    assert!(!raw.contains(CHOICE) && !raw.contains(DIGEST), "{raw}");
}

#[test]
fn a_work_satellite_holds_a_decide_to_the_same_gate() {
    for (gate, reason) in [
        (DecisionsGate::SwitchedOff, ActRefusal::DecisionsOff),
        (DecisionsGate::NotAccepted, ActRefusal::NotAccepted),
        (DecisionsGate::FocusClosed, ActRefusal::FocusClosed),
    ] {
        let r = rig(Egress::Work);
        r.set_gate(gate);
        r.run(&r.draft(5, choice("a")));
        assert_eq!(r.answers(), vec![refused(reason)], "{gate:?}");
        assert!(r.undecided(), "{gate:?}");
    }
}

/// A frame of every kind but the decide, as a work satellite may be sent one
/// (the primary never does): the satellite looks at the kind first, so these
/// need no valid proof to be dropped.
fn every_kind_but_a_decide(r: &Rig) -> Vec<(&'static str, ClientMsg)> {
    let proof = |n: u32| ActProof {
        action_id: id(n),
        created_at_ms: r.clock.wall_ms(),
        sig: "x".into(),
    };
    vec![
        ("send", signed_send(&r.key, r.clock.wall_ms(), 20, "hello")),
        (
            "stop",
            ClientMsg::DeviceActStop {
                host: HOST.into(),
                tag: TAG.into(),
                turn_id: None,
                proof: proof(21),
            },
        ),
        (
            "answer",
            ClientMsg::DeviceActAnswer {
                host: HOST.into(),
                tag: TAG.into(),
                tool_use_id: None,
                turn_id: "turn-1".into(),
                block_index: 0,
                option_index: 1,
                option_label: "SQLite".into(),
                proof: proof(22),
            },
        ),
        (
            "approve",
            ClientMsg::DeviceActApprove {
                host: HOST.into(),
                tag: TAG.into(),
                card_id: "c".repeat(43),
                card_digest: DIGEST.into(),
                nonce: "n".repeat(22),
                answer: crate::ipc::protocol::DeviceApproveAnswer::AllowOnce,
                proof: proof(23),
            },
        ),
        (
            "status",
            ClientMsg::DeviceActStatus {
                host: HOST.into(),
                action_ids: vec![id(24)],
            },
        ),
    ]
}

#[test]
fn a_work_satellite_drops_every_other_kind_counted_and_does_nothing_for_it() {
    let r = rig(Egress::Work);
    let kinds = every_kind_but_a_decide(&r);
    let n = kinds.len() as u64;
    for (what, msg) in &kinds {
        r.exec.run(DEVICE, msg);
        assert!(
            r.answers().is_empty(),
            "{what}: no reply, not even a refusal"
        );
        assert!(r.undecided(), "{what}");
        assert!(r.sessions_untouched(), "{what}");
        assert_eq!(
            r.target.sent.load(Ordering::SeqCst),
            0,
            "{what}: nothing handed to a session"
        );
    }
    assert_eq!(r.exec.work_drops(), n, "each one is counted");
    assert!(r.lines().is_empty(), "nothing is logged either");
}

#[test]
fn a_work_satellite_between_drops_still_runs_its_decide() {
    let r = rig(Egress::Work);
    for (_, msg) in every_kind_but_a_decide(&r) {
        r.exec.run(DEVICE, &msg);
    }
    r.run(&r.draft(6, choice("a")));
    assert_eq!(r.answers(), vec![received(), answered(Some("a"))]);
    assert_eq!(r.exec.work_drops(), 5);
}

#[test]
fn a_personal_satellite_counts_no_drop_for_any_kind() {
    let r = rig(Egress::Personal);
    for (_, msg) in every_kind_but_a_decide(&r) {
        r.exec.run(DEVICE, &msg);
    }
    assert_eq!(r.exec.work_drops(), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// the checks that come before the registry
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn each_gate_answer_is_its_own_refusal_recorded_and_nothing_is_received_or_decided() {
    for answer in [choice("a"), DeviceDecisionAnswer::Dismiss] {
        for (gate, reason) in [
            (DecisionsGate::SwitchedOff, ActRefusal::DecisionsOff),
            (DecisionsGate::NotAccepted, ActRefusal::NotAccepted),
            (DecisionsGate::FocusClosed, ActRefusal::FocusClosed),
        ] {
            let r = rig(Egress::Personal);
            r.set_gate(gate);
            r.run(&r.draft(6, answer.clone()));
            assert_eq!(r.answers(), vec![refused(reason)], "{gate:?}");
            assert!(r.undecided(), "{gate:?}");
            assert!(r.sessions_untouched(), "{gate:?}");
            let lines = r.lines();
            assert!(
                !lines.iter().any(|e| e.result == Some(ActState::Received)),
                "{gate:?}: no received line for a refusal"
            );
            // The result is recorded: a decision line that says refused, and why.
            assert!(
                decide_lines(&lines)
                    .iter()
                    .any(|e| e.result == Some(ActState::Refused) && e.reason == Some(reason)),
                "{gate:?}: {lines:?}"
            );
        }
    }
}

#[test]
fn a_watch_is_refused_not_answerable_and_the_registry_is_never_asked() {
    let r = rig(Egress::Personal);
    r.set_standing(r.accepted_as(DeviceKind::Watch));
    for (n, answer) in [(7, choice("a")), (8, DeviceDecisionAnswer::Dismiss)] {
        r.run(&r.draft(n, answer));
    }
    assert_eq!(
        r.answers(),
        vec![
            refused(ActRefusal::NotAnswerable),
            refused(ActRefusal::NotAnswerable)
        ]
    );
    assert!(r.undecided());
    assert!(r.sessions_untouched());
    assert!(!r
        .lines()
        .iter()
        .any(|e| e.result == Some(ActState::Received)));
}

#[test]
fn a_device_this_mac_does_not_accept_or_has_revoked_is_refused_with_its_own_reason() {
    for (standing, reason) in [
        (Standing::NotAccepted, ActRefusal::NotAccepted),
        (Standing::Revoked, ActRefusal::Revoked),
    ] {
        let r = rig(Egress::Personal);
        r.set_standing(standing);
        r.run(&r.draft(9, choice("a")));
        assert_eq!(r.answers(), vec![refused(reason)]);
        assert!(r.undecided());
        assert!(r.sessions_untouched());
    }
}

#[test]
fn a_signature_that_is_not_the_pinned_keys_for_this_host_and_this_decide_is_refused_bad_proof() {
    // Random bytes for a signature.
    let r = rig(Egress::Personal);
    let d = r.draft(10, choice("a"));
    r.exec
        .run(DEVICE, &d.frame(URL_SAFE_NO_PAD.encode([7u8; 70])));
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    assert!(r.undecided());

    // Another key.
    let r = rig(Egress::Personal);
    r.exec
        .run(DEVICE, &r.draft(11, choice("a")).sign(&TestKey::new()));
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    assert!(r.undecided());

    // Signed for another host: this satellite's own name decides.
    let r = rig(Egress::Personal);
    let mut d = r.draft(12, choice("a"));
    d.host_signed = "other-host".into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    assert!(r.undecided());

    // Signed for another focus.
    let r = rig(Egress::Personal);
    let mut d = r.draft(13, choice("a"));
    d.tag_signed = "focus-b".into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);

    // Signed as another verb (an approve's signature cannot answer a decision).
    let r = rig(Egress::Personal);
    let mut d = r.draft(14, choice("a"));
    d.kind_signed = "approve".into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    assert!(r.undecided());
}

#[test]
fn what_the_signature_covers_cannot_be_changed_after_signing() {
    let r = rig(Egress::Personal);
    let signed = r.draft(15, choice("a"));
    let sig = match signed.sign(&r.key) {
        ClientMsg::DeviceActDecide { proof, .. } => proof.sig,
        other => panic!("{other:?}"),
    };
    // Another choice, Dismiss instead of a choice, another digest, another request.
    let mut swapped_choice = signed.clone();
    swapped_choice.answer = choice("b");
    let mut dismissed = signed.clone();
    dismissed.answer = DeviceDecisionAnswer::Dismiss;
    let mut other_digest = signed.clone();
    other_digest.digest = OTHER_DIGEST.into();
    let mut other_request = signed.clone();
    other_request.request_id = "11111111-2222-4333-8444-555555555555".into();
    for (what, altered) in [
        ("choice", swapped_choice),
        ("dismiss", dismissed),
        ("digest", other_digest),
        ("request", other_request),
    ] {
        r.exec.run(DEVICE, &altered.frame(sig.clone()));
        assert_eq!(
            r.answers().last(),
            Some(&refused(ActRefusal::BadProof)),
            "{what}"
        );
    }
    assert!(r.undecided());
    // The genuine frame is still taken: a forgery did not use up its action id.
    r.exec.run(DEVICE, &signed.frame(sig));
    assert_eq!(r.answers().last(), Some(&answered(Some("a"))));
    assert_eq!(r.decided(), 1);
}

#[test]
fn a_malformed_decide_is_refused_malformed_before_anything_else_is_looked_at() {
    let uuid_simple = REQUEST.replace('-', "");
    let cases: Vec<(&str, Draft)> = {
        let base = |n| Draft::new(0, n, choice("a"));
        let mut v = Vec::new();
        let mut d = base(20);
        d.request_id = "not-a-uuid".into();
        v.push(("request id that is not a uuid", d));
        let mut d = base(21);
        d.request_id = uuid_simple;
        v.push(("request id without hyphens", d));
        let mut d = base(22);
        d.request_id = String::new();
        v.push(("empty request id", d));
        let mut d = base(23);
        d.digest = DIGEST[..42].into();
        v.push(("digest of 42 characters", d));
        let mut d = base(24);
        d.digest = format!("{DIGEST}A");
        v.push(("digest of 44 characters", d));
        let mut d = base(25);
        d.digest = format!("{}+", &DIGEST[..42]);
        v.push(("digest with a character outside base64url", d));
        let mut d = base(26);
        d.answer = choice("");
        v.push(("empty choice id", d));
        let mut d = base(27);
        d.answer = choice(&"x".repeat(201));
        v.push(("choice id of 201 bytes", d));
        let mut d = base(28);
        d.answer = choice("a\nb");
        v.push(("choice id with a newline", d));
        let mut d = base(29);
        d.answer = choice("a\u{0}b");
        v.push(("choice id with a NUL", d));
        let mut d = base(30);
        d.answer = choice("a\u{7f}");
        v.push(("choice id with DEL", d));
        let mut d = base(31);
        d.answer = DeviceDecisionAnswer::Unknown;
        v.push(("an answer kind this daemon does not know", d));
        v
    };
    for (what, mut d) in cases {
        // Every one of them signed by a key that is NOT the pinned one, and sent by
        // a device this Mac does not accept: shape comes first of all.
        d.created_ms = 0;
        let r = rig(Egress::Personal);
        r.set_standing(Standing::NotAccepted);
        r.exec.run(DEVICE, &d.sign(&TestKey::new()));
        assert_eq!(r.answers(), vec![refused(ActRefusal::Malformed)], "{what}");
        assert!(r.undecided(), "{what}");
        assert!(r.sessions_untouched(), "{what}");

        // And for an accepted device with a good signature and an open gate.
        let r = rig(Egress::Personal);
        let mut d = d.clone();
        d.created_ms = r.clock.wall_ms();
        r.run(&d);
        assert_eq!(r.answers(), vec![refused(ActRefusal::Malformed)], "{what}");
        assert!(r.undecided(), "{what}");
        assert!(
            !r.lines()
                .iter()
                .any(|e| e.result == Some(ActState::Received)),
            "{what}: nothing was received"
        );
    }
}

#[test]
fn freshness_is_sixty_seconds_back_and_ten_ahead_on_this_machines_clock() {
    // (signed this many ms ago, the refusal or none). 59.5 s old is inside 60 s;
    // 61 s is not; exactly 10 s ahead is inside the allowance (a moment later it
    // is less than 10 s ahead); 11 s ahead is a clock that is wrong.
    for (age_ms, want) in [
        (61_000i64, Some(ActRefusal::Expired)),
        (59_500, None),
        (-10_000, None),
        (-11_000, Some(ActRefusal::ClockSkew)),
    ] {
        let r = rig(Egress::Personal);
        let at = (r.clock.wall_ms() as i64 - age_ms) as u64;
        r.run(&Draft::new(at, 40, choice("a")));
        match want {
            Some(reason) => {
                assert_eq!(r.answers(), vec![refused(reason)], "{age_ms}");
                assert!(r.undecided(), "{age_ms}");
            }
            None => assert_eq!(
                r.answers(),
                vec![received(), answered(Some("a"))],
                "{age_ms}: received, answered"
            ),
        }
    }
    // The 60 s runs on this machine's clock: later, the same answer has expired.
    let r = rig(Egress::Personal);
    let d = r.draft(41, choice("a"));
    r.clock.advance(Duration::from_secs(61));
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::Expired)]);
    assert!(r.undecided());
}

#[test]
fn a_decide_is_not_held_to_the_longer_expiry_of_a_message() {
    // 90 s old would still do for a message (120 s); a decision's answer is 60 s.
    let r = rig(Egress::Personal);
    let at = r.clock.wall_ms() - 90_000;
    r.run(&Draft::new(at, 42, choice("a")));
    assert_eq!(r.answers(), vec![refused(ActRefusal::Expired)]);
}

#[test]
fn the_hourly_allowance_refuses_the_121st_decide_and_a_decide_does_not_spend_the_message_bucket() {
    let r = rig(Egress::Personal);
    for n in 0..120u32 {
        r.run(&r.draft(1_000 + n, choice("a")));
    }
    assert_eq!(r.decided(), 120);
    r.run(&r.draft(2_000, choice("a")));
    assert_eq!(r.answers().last(), Some(&refused(ActRefusal::RateLimited)));
    assert_eq!(r.decided(), 120, "the 121st was not decided");

    // A decide spends the hourly allowance only: with 3 decides made, a message
    // right after them is not held back by the 2 s message bucket, and a decide
    // right after a message is not either.
    let r = rig(Egress::Personal);
    for n in 0..3u32 {
        r.run(&r.draft(3_000 + n, choice("a")));
    }
    r.exec.run(
        DEVICE,
        &signed_send(&r.key, r.clock.wall_ms(), 3_100, "hello"),
    );
    assert_eq!(
        r.answers().last(),
        Some(&received()),
        "a message right after decides is taken: {:?}",
        r.answers()
    );
    assert_eq!(r.target.sent.load(Ordering::SeqCst), 1);
    r.run(&r.draft(3_200, choice("a")));
    assert_eq!(r.answers().last(), Some(&answered(Some("a"))));
    assert_eq!(r.decided(), 4);
}

// ═════════════════════════════════════════════════════════════════════════════
// what the registry says becomes what the device is told
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_registrys_answers_become_what_the_device_is_told() {
    let elsewhere = |by: Option<&str>, c: Option<&str>| DeviceDecideResult::AnsweredElsewhere {
        by: by.map(str::to_string),
        choice: c.map(str::to_string),
    };
    let cases: Vec<(DeviceDecideResult, Answer)> = vec![
        (DeviceDecideResult::Applied, answered(Some(CHOICE))),
        // The Mac itself answered first: `by` is this host's name.
        (
            elsewhere(None, Some("b")),
            (
                ActState::AnsweredElsewhere,
                None,
                Some(HOST.into()),
                Some("b".into()),
            ),
        ),
        // Another device did, and dismissed.
        (
            elsewhere(Some("Second iPad"), None),
            (
                ActState::AnsweredElsewhere,
                None,
                Some("Second iPad".into()),
                None,
            ),
        ),
        (DeviceDecideResult::TimedOut, refused(ActRefusal::TimedOut)),
        (
            DeviceDecideResult::NotPending,
            refused(ActRefusal::NotPending),
        ),
        (
            DeviceDecideResult::RequestChanged,
            refused(ActRefusal::RequestChanged),
        ),
        (
            DeviceDecideResult::NotAnswerable,
            refused(ActRefusal::NotAnswerable),
        ),
        (
            DeviceDecideResult::Malformed,
            refused(ActRefusal::Malformed),
        ),
        (
            DeviceDecideResult::ClockSkew,
            refused(ActRefusal::ClockSkew),
        ),
        (
            DeviceDecideResult::WrongTag,
            refused(ActRefusal::FocusClosed),
        ),
    ];
    for (result, want) in cases {
        let r = rig(Egress::Personal);
        r.set_result(result.clone());
        r.run(&r.draft(50, choice(CHOICE)));
        assert_eq!(r.answers(), vec![received(), want.clone()], "{result:?}");
        assert_eq!(r.decided(), 1, "{result:?}");
        // Whatever the registry said, no session was written to or stopped.
        assert!(r.sessions_untouched(), "{result:?}");
        // The last line of the action says what happened, as a decision line
        // (a refusal after the record was made is written as a refused action).
        let lines = r.lines();
        let last = lines
            .iter()
            .rev()
            .find(|e| e.action_id == id(50))
            .expect("a line for the action");
        assert_eq!(last.result, Some(want.0), "{result:?}");
        assert_eq!(last.reason, want.1, "{result:?}");
        assert!(!r.raw_log().contains(CHOICE), "{result:?}: the choice id");
    }
}

#[test]
fn a_dismiss_that_lost_the_race_is_told_what_the_winner_chose() {
    let r = rig(Egress::Personal);
    r.set_result(DeviceDecideResult::AnsweredElsewhere {
        by: Some("Second iPad".into()),
        choice: Some("approve".into()),
    });
    r.run(&r.draft(51, DeviceDecisionAnswer::Dismiss));
    // What the winner chose is told; the loser's own Dismiss is not what is reported.
    assert_eq!(
        r.answers().last(),
        Some(&(
            ActState::AnsweredElsewhere,
            None,
            Some("Second iPad".into()),
            Some("approve".into())
        ))
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// a repeat of the same frame
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_repeat_of_an_answered_frame_is_told_its_answer_even_after_the_proof_window_and_decides_nothing(
) {
    let r = rig(Egress::Personal);
    let d = r.draft(60, choice(CHOICE));
    r.run(&d);
    r.run(&d);
    r.clock.advance(Duration::from_secs(61));
    r.run(&d);
    let answers = r.answers();
    assert_eq!(answers.len(), 4, "{answers:?}");
    assert_eq!(answers[2], answered(Some(CHOICE)));
    assert_eq!(answers[3], answered(Some(CHOICE)));
    assert_eq!(r.decided(), 1, "the registry was asked once");
}

#[test]
fn a_repeat_of_a_frame_that_lost_the_race_is_told_who_won_and_decides_nothing() {
    let r = rig(Egress::Personal);
    r.set_result(DeviceDecideResult::AnsweredElsewhere {
        by: None,
        choice: Some("b".into()),
    });
    let d = r.draft(61, choice("a"));
    r.run(&d);
    // Whatever the registry would say now, this frame lost.
    r.set_result(DeviceDecideResult::Applied);
    r.run(&d);
    let lost = (
        ActState::AnsweredElsewhere,
        None,
        Some(HOST.to_string()),
        Some("b".to_string()),
    );
    assert_eq!(r.answers(), vec![received(), lost.clone(), lost]);
    assert_eq!(r.decided(), 1);
}

#[test]
fn a_repeat_of_a_frame_the_registry_refused_is_told_the_refusal_and_never_decided() {
    for (result, reason) in [
        (DeviceDecideResult::TimedOut, ActRefusal::TimedOut),
        (DeviceDecideResult::NotPending, ActRefusal::NotPending),
        (
            DeviceDecideResult::RequestChanged,
            ActRefusal::RequestChanged,
        ),
        (DeviceDecideResult::NotAnswerable, ActRefusal::NotAnswerable),
        (DeviceDecideResult::Malformed, ActRefusal::Malformed),
        (DeviceDecideResult::ClockSkew, ActRefusal::ClockSkew),
        (DeviceDecideResult::WrongTag, ActRefusal::FocusClosed),
    ] {
        let r = rig(Egress::Personal);
        r.set_result(result.clone());
        let d = r.draft(62, choice("a"));
        r.run(&d);
        // Whatever the registry would say now, this action id was refused.
        r.set_result(DeviceDecideResult::Applied);
        r.run(&d);
        r.clock.advance(Duration::from_secs(61));
        r.run(&d);
        assert_eq!(
            r.answers(),
            vec![
                received(),
                refused(reason),
                refused(reason),
                refused(reason)
            ],
            "{result:?}"
        );
        assert_eq!(r.decided(), 1, "{result:?}");
    }
}

#[test]
fn a_refusal_by_the_gate_is_final_for_that_action_id_after_the_gate_opens_again() {
    for answer in [choice("a"), DeviceDecisionAnswer::Dismiss] {
        for (gate, reason) in [
            (DecisionsGate::SwitchedOff, ActRefusal::DecisionsOff),
            (DecisionsGate::NotAccepted, ActRefusal::NotAccepted),
            (DecisionsGate::FocusClosed, ActRefusal::FocusClosed),
        ] {
            let r = rig(Egress::Personal);
            r.set_gate(gate);
            let d = r.draft(63, answer.clone());
            r.run(&d);
            // The gate opens again: the same frame is told the recorded refusal.
            r.set_gate(DecisionsGate::Open);
            r.run(&d);
            assert_eq!(
                r.answers(),
                vec![refused(reason), refused(reason)],
                "{answer:?} after {gate:?}"
            );
            assert!(r.undecided(), "{answer:?} after {gate:?}");
        }
    }
}

#[test]
fn a_refused_frame_is_told_the_recorded_reason_at_59_seconds_and_at_61_seconds() {
    // A proof is fresh for 60 s; the record of an action is kept 10 minutes.
    let r = rig(Egress::Personal);
    r.set_gate(DecisionsGate::SwitchedOff);
    let d = r.draft(64, choice("a"));
    r.run(&d);
    r.set_gate(DecisionsGate::Open);
    r.clock.advance(Duration::from_secs(59));
    r.run(&d);
    r.clock.advance(Duration::from_secs(2));
    r.run(&d);
    assert_eq!(
        r.answers(),
        vec![refused(ActRefusal::DecisionsOff); 3],
        "the RECORDED reason, never `expired`"
    );
    assert!(r.undecided());
}

#[test]
fn a_clock_skew_or_rate_limit_refusal_is_final_for_that_action_id() {
    // 11 s ahead is refused; two seconds later the frame would be 9 s ahead and
    // pass the freshness check, but it was refused.
    let r = rig(Egress::Personal);
    let d = Draft::new(r.clock.wall_ms() + 11_000, 65, choice("a"));
    r.run(&d);
    r.clock.advance(Duration::from_secs(2));
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::ClockSkew); 2]);
    assert!(r.undecided());

    let r = rig(Egress::Personal);
    for n in 0..120u32 {
        r.run(&r.draft(4_000 + n, choice("a")));
    }
    let over = r.draft(4_500, choice("a"));
    r.run(&over);
    r.clock.advance(Duration::from_secs(61));
    r.run(&over);
    assert_eq!(
        &r.answers()[r.answers().len() - 2..],
        &[
            refused(ActRefusal::RateLimited),
            refused(ActRefusal::RateLimited)
        ]
    );
    assert_eq!(r.decided(), 120);
}

#[test]
fn a_new_action_id_for_the_same_decision_is_a_new_action_and_is_taken() {
    let r = rig(Egress::Personal);
    r.set_gate(DecisionsGate::SwitchedOff);
    r.run(&r.draft(66, choice("a")));
    r.set_gate(DecisionsGate::Open);
    r.run(&r.draft(67, choice("a")));
    let answers = r.answers();
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[0], refused(ActRefusal::DecisionsOff));
    assert_eq!(answers[1], received());
    assert_eq!(answers[2].0, ActState::Answered);
    assert_eq!(r.decided(), 1);
}

#[test]
fn a_not_accepted_refusal_is_final_only_for_a_frame_the_known_key_signed() {
    // Another key's frame with the right ids: refused, and the id is not burned.
    let r = rig(Egress::Personal);
    let accepted = r.stop_accepting();
    let d = r.draft(68, choice("a"));
    r.exec.run(DEVICE, &d.sign(&TestKey::new()));
    r.set_standing(accepted);
    r.run(&d);
    assert_eq!(
        r.answers().iter().map(|a| a.0).collect::<Vec<_>>(),
        vec![ActState::Refused, ActState::Received, ActState::Answered],
        "the genuine frame is taken: {:?}",
        r.answers()
    );

    // A frame the known key did sign is final, also once accepted again.
    let r = rig(Egress::Personal);
    let accepted = r.stop_accepting();
    let d = r.draft(69, choice("a"));
    r.run(&d);
    r.set_standing(accepted);
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::NotAccepted); 2]);
    assert!(r.undecided());
}

#[test]
fn a_forged_frame_does_not_poison_the_action_id_of_a_genuine_one() {
    let r = rig(Egress::Personal);
    let d = r.draft(70, choice("a"));
    r.exec.run(DEVICE, &d.sign(&TestKey::new()));
    r.run(&d);
    let answers = r.answers();
    assert_eq!(answers[0], refused(ActRefusal::BadProof));
    assert_eq!(answers.last().map(|a| a.0), Some(ActState::Answered));
    assert_eq!(r.decided(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// a restart over the same log file
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_gate_refusal_is_remembered_across_a_restart_and_the_log_holds_closed_facts_only() {
    let r = rig(Egress::Personal);
    r.set_gate(DecisionsGate::SwitchedOff);
    let d = r.draft(80, choice(CHOICE));
    r.run(&d);

    // After the restart the switch is on; the same frame is told the recorded
    // refusal and nothing is decided.
    let after = r.restart();
    after.exec.run(DEVICE, &d.sign(&r.key));
    assert_eq!(
        answers_of(&after.replies),
        vec![refused(ActRefusal::DecisionsOff)],
        "the recorded refusal, after a restart"
    );
    assert!(after.target.asked.lock().unwrap().is_empty());

    let raw = r.raw_log();
    assert!(raw.contains("answered_decision"), "{raw}");
    assert!(!raw.contains(CHOICE), "{raw}");
    assert!(!raw.contains(DIGEST), "{raw}");
}

#[test]
fn a_refusal_by_the_registry_is_remembered_across_a_restart() {
    for (result, reason) in [
        (DeviceDecideResult::TimedOut, ActRefusal::TimedOut),
        (
            DeviceDecideResult::RequestChanged,
            ActRefusal::RequestChanged,
        ),
        (DeviceDecideResult::NotPending, ActRefusal::NotPending),
    ] {
        let r = rig(Egress::Personal);
        r.set_result(result.clone());
        let d = r.draft(81, choice("a"));
        r.run(&d);
        let after = r.restart();
        // The registry would now take it; the frame was refused, and stays so.
        *after.target.result.lock().unwrap() = DeviceDecideResult::Applied;
        after.exec.run(DEVICE, &d.sign(&r.key));
        assert_eq!(
            answers_of(&after.replies),
            vec![refused(reason)],
            "{result:?}"
        );
        assert!(after.target.asked.lock().unwrap().is_empty(), "{result:?}");
    }
}

#[test]
fn an_answered_frame_is_never_decided_again_after_a_restart() {
    let r = rig(Egress::Personal);
    let d = r.draft(82, choice("a"));
    r.run(&d);
    let after = r.restart();
    after.exec.run(DEVICE, &d.sign(&r.key));
    let told = answers_of(&after.replies);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, ActState::Answered);
    assert!(after.target.asked.lock().unwrap().is_empty());
}

#[test]
fn a_decide_received_and_never_finished_is_lost_after_a_restart_and_never_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = log_path(&dir);
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();
    let d = Draft::new(clock.wall_ms(), 83, choice("a"));

    let (exec1, t1, _log1, _replies1) = start(&path, &clock, &key, Egress::Personal);
    *t1.panic_in_decide.lock().unwrap() = true;
    let crashed = catch_unwind(AssertUnwindSafe(|| exec1.run(DEVICE, &d.sign(&key))));
    assert!(crashed.is_err(), "the registry call panicked");
    drop(exec1);

    let (exec2, t2, _log2, replies2) = start(&path, &clock, &key, Egress::Personal);
    exec2.run(DEVICE, &d.sign(&key));
    let told: Vec<_> = answers_of(&replies2).iter().map(|a| (a.0, a.1)).collect();
    assert_eq!(
        told,
        vec![(ActState::Lost, Some(ActRefusal::MayHaveReached))]
    );
    assert!(t2.asked.lock().unwrap().is_empty(), "never decided again");
}

#[test]
fn a_rate_limited_refusal_survives_a_restart_once_its_line_is_written() {
    let r = rig(Egress::Personal);
    for n in 0..120u32 {
        r.run(&r.draft(5_000 + n, choice("a")));
    }
    let over = r.draft(5_500, choice("a"));
    r.run(&over);
    assert_eq!(r.answers().last(), Some(&refused(ActRefusal::RateLimited)));
    let after = r.restart();
    after.exec.run(DEVICE, &over.sign(&r.key));
    assert_eq!(
        answers_of(&after.replies),
        vec![refused(ActRefusal::RateLimited)]
    );
    assert!(after.target.asked.lock().unwrap().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// a decide is its own verb
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_verb_is_named_decide() {
    assert_eq!(ActKind::Decide.as_str(), "decide");
    assert_eq!(ActRefusal::DecisionsOff.as_str(), "decisions_off");
}
