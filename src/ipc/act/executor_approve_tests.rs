//! The satellite executor's **approve** verb (`device_act_approve`), with a stand-in
//! for the broker: the checks that are the executor's own (its own host name in
//! the signature, the pinned key, 60 s on its own clock, the one approvals gate,
//! the durable `received` record before the broker is asked) and how each answer
//! of the broker becomes what the device is told. The broker's own atomic
//! decision is proved against the real one in `tests/act_approvals.rs`.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::acceptances::Standing;
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::{ActKind, ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::{
    DeviceAnswerResult, DeviceApprove, DeviceApproveResult, DeviceDecision,
};
use crate::approvals::device::ApprovalsGate;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, DeviceApproveAnswer, ServerMsg};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};

const HOST: &str = "mac-a";
const DEVICE: &str = "dev-1";
const NAME: &str = "Hammer's iPhone";
const TAG: &str = "focus-a";
const CARD: &str = "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc";
const DIGEST: &str = "ThjzBpiZHBFN2s2luvM4AnCgGv_03fwJWMFiDjaOplw";
const NONCE: &str = "AAECAwQFBgcICQoLDA0ODw";

fn id(n: u32) -> String {
    format!("{n:08x}-1111-4111-8111-111111111111")
}

struct Target {
    standing: Mutex<HashMap<String, Standing>>,
    gate: Mutex<ApprovalsGate>,
    log: Arc<ActivityLog>,
    result: Mutex<DeviceApproveResult>,
    panic_in_approve: Mutex<bool>,
    /// The Device activity log's lines at the moment the broker was asked.
    log_at_approve: Mutex<Vec<Vec<ActivityEntry>>>,
    asked: Mutex<Vec<(String, String, DeviceDecision, String)>>,
    audits: Mutex<Vec<(String, String, ActRefusal)>>,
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
    fn approval_gate(&self, _tag: &str, _device_id: &str) -> ApprovalsGate {
        *self.gate.lock().unwrap()
    }
    fn approve(&self, req: &DeviceApprove<'_>) -> DeviceApproveResult {
        self.log_at_approve.lock().unwrap().push(self.log.load());
        self.asked.lock().unwrap().push((
            req.card_id.to_string(),
            req.nonce.to_string(),
            req.decision,
            req.device_name.to_string(),
        ));
        if *self.panic_in_approve.lock().unwrap() {
            panic!("the broker call panicked");
        }
        self.result.lock().unwrap().clone()
    }
    fn audit_refusal(&self, tag: &str, card_id: &str, _device_id: &str, reason: ActRefusal) {
        self.audits
            .lock()
            .unwrap()
            .push((tag.to_string(), card_id.to_string(), reason));
    }
    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[crate::ipc::act::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        panic!("an approve never sends a message")
    }
    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        panic!("an approve never stops a turn")
    }
}

struct Rig {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    _dir: tempfile::TempDir,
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
        gate: Mutex::new(ApprovalsGate::Open),
        log: Arc::clone(log),
        result: Mutex::new(DeviceApproveResult::Applied {
            outcome: "allowed_once".into(),
        }),
        panic_in_approve: Mutex::new(false),
        log_at_approve: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        audits: Mutex::new(Vec::new()),
        known: Mutex::new(None),
    })
}

fn rig(egress: Egress) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
    let key = TestKey::new();
    let target = target(&log, &key);
    let clock = Arc::new(ActClock::default());
    let (exec, _rx) = ActExecutor::new(
        HOST.into(),
        egress,
        Arc::clone(&clock),
        Arc::clone(&log),
        Arc::clone(&target) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    Rig {
        exec,
        target,
        clock,
        log,
        replies,
        key,
        _dir: dir,
    }
}

/// A signed approve, written out from the wire contract.
struct Draft {
    n: u32,
    created_ms: u64,
    answer: DeviceApproveAnswer,
    card_id: String,
    nonce: String,
    host_signed: String,
}

impl Draft {
    fn new(created_ms: u64, n: u32, answer: DeviceApproveAnswer) -> Self {
        Self {
            n,
            created_ms,
            answer,
            card_id: CARD.into(),
            nonce: NONCE.into(),
            host_signed: HOST.into(),
        }
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let body = format!(
            "{}\n{DIGEST}\n{}\n{}",
            self.card_id,
            self.answer.as_str(),
            self.nonce
        );
        let bytes = format!(
            "nostromo-act/1\napprove\n{DEVICE}\n{}\n{TAG}\n{}\n{}\n{}",
            self.host_signed,
            id(self.n),
            self.created_ms,
            URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
        )
        .into_bytes();
        ClientMsg::DeviceActApprove {
            host: HOST.into(),
            tag: TAG.into(),
            card_id: self.card_id.clone(),
            card_digest: DIGEST.into(),
            nonce: self.nonce.clone(),
            answer: self.answer,
            proof: ActProof {
                action_id: id(self.n),
                created_at_ms: self.created_ms,
                sig: key.sign(&bytes),
            },
        }
    }
}

type Answer = (ActState, Option<ActRefusal>, Option<String>, Option<String>);

impl Rig {
    fn draft(&self, n: u32, answer: DeviceApproveAnswer) -> Draft {
        Draft::new(self.clock.wall_ms(), n, answer)
    }

    fn run(&self, d: &Draft) {
        self.exec.run(DEVICE, &d.sign(&self.key));
    }

    fn answers(&self) -> Vec<Answer> {
        self.replies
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

    fn lines(&self) -> Vec<ActivityEntry> {
        self.log.load()
    }

    fn untouched(&self) -> bool {
        self.target.asked.lock().unwrap().is_empty()
    }
}

fn refused(reason: ActRefusal) -> Answer {
    (ActState::Refused, Some(reason), None, None)
}

fn received() -> Answer {
    (ActState::Received, None, None, None)
}

#[test]
fn the_received_record_is_on_disk_before_the_broker_is_asked() {
    let r = rig(Egress::Personal);
    let d = r.draft(1, DeviceApproveAnswer::AllowOnce);
    r.run(&d);
    let seen = r.target.log_at_approve.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "the broker was asked once");
    assert!(
        seen[0].iter().any(|e| e.action_id == id(1)
            && e.result == Some(ActState::Received)
            && e.kind == ActivityKind::ApprovedRequest),
        "no received line when the broker was asked: {:?}",
        seen[0]
    );
    assert_eq!(
        r.answers(),
        vec![
            received(),
            (
                ActState::Answered,
                None,
                Some(NAME.into()),
                Some("allow_once".into())
            )
        ]
    );
    // One line says it was answered, as an approval, and it holds no text.
    let lines = r.lines();
    assert!(lines
        .iter()
        .any(|e| e.kind == ActivityKind::ApprovedRequest && e.result == Some(ActState::Answered)));
    assert!(!serde_json::to_string(&lines).unwrap().contains(NONCE));
}

#[test]
fn a_deny_is_logged_as_a_denied_request() {
    let r = rig(Egress::Personal);
    *r.target.result.lock().unwrap() = DeviceApproveResult::Applied {
        outcome: "denied".into(),
    };
    r.run(&r.draft(2, DeviceApproveAnswer::Deny));
    assert!(r
        .lines()
        .iter()
        .any(|e| e.kind == ActivityKind::DeniedRequest && e.result == Some(ActState::Answered)));
    assert_eq!(r.target.asked.lock().unwrap()[0].2, DeviceDecision::Deny);
}

#[test]
fn an_approve_received_and_never_finished_is_lost_after_a_restart_and_never_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device-activity.jsonl");
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();
    let d = Draft::new(clock.wall_ms(), 3, DeviceApproveAnswer::AllowOnce);

    let log1 = Arc::new(ActivityLog::open(&path));
    let t1 = target(&log1, &key);
    *t1.panic_in_approve.lock().unwrap() = true;
    let (exec1, _rx) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log1),
        Arc::clone(&t1) as Arc<dyn ActTarget>,
    );
    let crashed = catch_unwind(AssertUnwindSafe(|| exec1.run(DEVICE, &d.sign(&key))));
    assert!(crashed.is_err(), "the broker call panicked");
    drop(exec1);

    let log2 = Arc::new(ActivityLog::open(&path));
    let t2 = target(&log2, &key);
    let (exec2, _rx2) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log2),
        Arc::clone(&t2) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec2.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    exec2.run(DEVICE, &d.sign(&key));
    let told: Vec<_> = replies
        .lock()
        .unwrap()
        .iter()
        .map(|m| match m {
            ServerMsg::DeviceActResult { state, reason, .. } => (*state, *reason),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        told,
        vec![(ActState::Lost, Some(ActRefusal::MayHaveReached))]
    );
    assert!(t2.asked.lock().unwrap().is_empty(), "never answered again");
}

#[test]
fn each_gate_answer_is_its_own_refusal_and_nothing_is_recorded_or_asked() {
    for (gate, reason) in [
        (ApprovalsGate::SwitchedOff, ActRefusal::ApprovalsOff),
        (ApprovalsGate::NotAccepted, ActRefusal::NotAccepted),
        (ApprovalsGate::FocusClosed, ActRefusal::FocusClosed),
        (ApprovalsGate::Unknown, ActRefusal::FocusClosed),
    ] {
        let r = rig(Egress::Personal);
        *r.target.gate.lock().unwrap() = gate;
        r.run(&r.draft(4, DeviceApproveAnswer::AllowOnce));
        assert_eq!(r.answers(), vec![refused(reason)], "{gate:?}");
        assert!(r.untouched(), "{gate:?}");
        assert!(
            !r.lines()
                .iter()
                .any(|e| e.result == Some(ActState::Received)),
            "{gate:?}: no received line for a refusal"
        );
    }
}

#[test]
fn the_satellite_checks_the_signature_for_its_own_host_the_pinned_key_and_sixty_seconds() {
    // Signed for another host: this satellite's own name decides.
    let r = rig(Egress::Personal);
    let mut d = r.draft(5, DeviceApproveAnswer::AllowOnce);
    d.host_signed = "other-host".into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    // Signed by a key that is not the pinned one.
    let r = rig(Egress::Personal);
    let d = r.draft(6, DeviceApproveAnswer::AllowOnce);
    r.exec.run(DEVICE, &d.sign(&TestKey::new()));
    assert_eq!(r.answers(), vec![refused(ActRefusal::BadProof)]);
    // 61 s old on this clock is expired; 59 s is fresh; 11 s ahead is skew.
    for (age_ms, want) in [
        (61_000i64, Some(ActRefusal::Expired)),
        (59_000, None),
        (-11_000, Some(ActRefusal::ClockSkew)),
    ] {
        let r = rig(Egress::Personal);
        let at = (r.clock.wall_ms() as i64 - age_ms) as u64;
        r.run(&Draft::new(at, 7, DeviceApproveAnswer::AllowOnce));
        match want {
            Some(reason) => {
                assert_eq!(r.answers(), vec![refused(reason)], "{age_ms}");
                assert!(r.untouched());
            }
            None => assert_eq!(r.answers().len(), 2, "{age_ms}: received, answered"),
        }
    }
    // The 60 s runs on this machine's clock: later, the same answer has expired.
    let r = rig(Egress::Personal);
    let d = r.draft(8, DeviceApproveAnswer::AllowOnce);
    r.clock.advance(Duration::from_secs(61));
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::Expired)]);
}

#[test]
fn a_malformed_approve_is_refused_before_anything_else_is_looked_at() {
    let r = rig(Egress::Personal);
    let mut d = r.draft(9, DeviceApproveAnswer::AllowOnce);
    d.nonce = "short".into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::Malformed)]);
    let r = rig(Egress::Personal);
    let mut d = r.draft(10, DeviceApproveAnswer::Unknown);
    d.nonce = NONCE.into();
    r.run(&d);
    assert_eq!(r.answers(), vec![refused(ActRefusal::Malformed)]);
    assert!(r.untouched());
}

#[test]
fn a_work_satellite_drops_an_approve_without_answering_or_asking() {
    let r = rig(Egress::Work);
    r.run(&r.draft(11, DeviceApproveAnswer::AllowOnce));
    assert!(r.answers().is_empty());
    assert!(r.untouched());
    assert_eq!(r.exec.work_drops(), 1);
}

#[test]
fn the_brokers_answers_become_what_the_device_is_told() {
    let cases: Vec<(DeviceApproveResult, Answer)> = vec![
        (
            DeviceApproveResult::AnsweredElsewhere {
                by: None,
                choice: Some(DeviceDecision::Deny),
            },
            (
                ActState::AnsweredElsewhere,
                None,
                Some(HOST.into()),
                Some("deny".into()),
            ),
        ),
        (
            DeviceApproveResult::AnsweredElsewhere {
                by: Some("Second iPad".into()),
                choice: Some(DeviceDecision::AllowOnce),
            },
            (
                ActState::AnsweredElsewhere,
                None,
                Some("Second iPad".into()),
                Some("allow_once".into()),
            ),
        ),
        (DeviceApproveResult::TimedOut, refused(ActRefusal::TimedOut)),
        (
            DeviceApproveResult::NotPending,
            refused(ActRefusal::NotPending),
        ),
        (
            DeviceApproveResult::RequestChanged,
            refused(ActRefusal::RequestChanged),
        ),
        (
            DeviceApproveResult::ClockSkew,
            refused(ActRefusal::ClockSkew),
        ),
        (
            DeviceApproveResult::DenyOnly(crate::approvals::device::DenyOnly::RemoteCommand),
            refused(ActRefusal::DenyOnly),
        ),
        (
            DeviceApproveResult::WrongTag,
            refused(ActRefusal::FocusClosed),
        ),
    ];
    for (result, want) in cases {
        let r = rig(Egress::Personal);
        *r.target.result.lock().unwrap() = result.clone();
        r.run(&r.draft(12, DeviceApproveAnswer::AllowOnce));
        assert_eq!(r.answers(), vec![received(), want.clone()], "{result:?}");
        // A refusal after the broker was asked is audited, with the card id and
        // the code only.
        if want.0 == ActState::Refused {
            let audits = r.target.audits.lock().unwrap().clone();
            assert_eq!(
                audits,
                vec![(TAG.to_string(), CARD.to_string(), want.1.unwrap())]
            );
        }
    }
}

#[test]
fn a_refusal_before_the_broker_is_audited_too() {
    let r = rig(Egress::Personal);
    let mut d = r.draft(13, DeviceApproveAnswer::AllowOnce);
    d.host_signed = "other-host".into();
    r.run(&d);
    assert_eq!(
        r.target.audits.lock().unwrap().clone(),
        vec![(TAG.to_string(), CARD.to_string(), ActRefusal::BadProof)]
    );
}

#[test]
fn an_action_id_seen_before_answers_its_recorded_state_and_asks_nothing_more() {
    let r = rig(Egress::Personal);
    let d = r.draft(14, DeviceApproveAnswer::AllowOnce);
    r.run(&d);
    r.run(&d);
    let answers = r.answers();
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[2].0, ActState::Answered);
    assert_eq!(r.target.asked.lock().unwrap().len(), 1);
    // Keep the verb's kind in the unit.
    assert_eq!(ActKind::Approve.as_str(), "approve");
}

// ═════════════════════════════════════════════════════════════════════════════
// A refused signed answer stays refused (`device-approvals-refused-replay-and-report-order`)
//
// The rule: a device's Allow counts only if it was signed for a card the device
// was entitled to hold AT THE TIME IT SIGNED, and is delivered while that is
// still true; anything refused is refused for good. Here: the executor's own
// record of an action id. The proof is valid 60 s; the record outlives it
// (10 minutes), so a refused frame replayed at 59 s or at 61 s gets the
// RECORDED reason, never `expired`.
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_refusal_by_the_gate_is_final_for_that_action_id_after_the_gate_opens_again() {
    for answer in [DeviceApproveAnswer::AllowOnce, DeviceApproveAnswer::Deny] {
        for (gate, reason) in [
            (ApprovalsGate::SwitchedOff, ActRefusal::ApprovalsOff),
            (ApprovalsGate::NotAccepted, ActRefusal::NotAccepted),
            (ApprovalsGate::FocusClosed, ActRefusal::FocusClosed),
            (ApprovalsGate::Unknown, ActRefusal::FocusClosed),
        ] {
            let r = rig(Egress::Personal);
            *r.target.gate.lock().unwrap() = gate;
            let d = r.draft(40, answer);
            r.run(&d);
            // The gate opens again: the same frame (same action id, same proof)
            // is told the recorded refusal, and the broker is never asked.
            *r.target.gate.lock().unwrap() = ApprovalsGate::Open;
            r.run(&d);
            assert_eq!(
                r.answers(),
                vec![refused(reason), refused(reason)],
                "{answer:?} after {gate:?}: the replay is told the RECORDED reason"
            );
            assert!(
                r.untouched(),
                "{answer:?} after {gate:?}: nothing was decided"
            );
        }
    }
}

#[test]
fn a_refusal_is_of_the_action_id_a_new_answer_to_the_same_card_is_taken() {
    let r = rig(Egress::Personal);
    *r.target.gate.lock().unwrap() = ApprovalsGate::SwitchedOff;
    r.run(&r.draft(41, DeviceApproveAnswer::AllowOnce));
    *r.target.gate.lock().unwrap() = ApprovalsGate::Open;
    // A fresh answer (new action id, signed now) is a different action.
    r.run(&r.draft(42, DeviceApproveAnswer::AllowOnce));
    let answers = r.answers();
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[0], refused(ActRefusal::ApprovalsOff));
    assert_eq!(answers[1], received());
    assert_eq!(answers[2].0, ActState::Answered);
    assert_eq!(r.target.asked.lock().unwrap().len(), 1);
}

#[test]
fn a_refused_action_id_is_told_the_recorded_reason_at_59_seconds_and_at_61_seconds() {
    // Numbers: the proof is fresh for 60 s; the record of an action is kept 10
    // minutes. At 61 s the proof has expired, and the record still answers.
    let r = rig(Egress::Personal);
    *r.target.gate.lock().unwrap() = ApprovalsGate::SwitchedOff;
    let d = r.draft(43, DeviceApproveAnswer::AllowOnce);
    r.run(&d);
    *r.target.gate.lock().unwrap() = ApprovalsGate::Open;

    r.clock.advance(Duration::from_secs(59));
    r.run(&d);
    r.clock.advance(Duration::from_secs(2));
    r.run(&d);

    assert_eq!(
        r.answers(),
        vec![
            refused(ActRefusal::ApprovalsOff),
            refused(ActRefusal::ApprovalsOff),
            // The RECORDED reason (approvals_off), not `expired`: it is the
            // record that answers a frame it has seen.
            refused(ActRefusal::ApprovalsOff),
        ]
    );
    assert!(r.untouched());
}

#[test]
fn every_refusal_the_broker_gives_is_final_for_that_action_id() {
    for (result, reason) in [
        (DeviceApproveResult::TimedOut, ActRefusal::TimedOut),
        (DeviceApproveResult::NotPending, ActRefusal::NotPending),
        (
            DeviceApproveResult::RequestChanged,
            ActRefusal::RequestChanged,
        ),
        (DeviceApproveResult::ClockSkew, ActRefusal::ClockSkew),
        (
            DeviceApproveResult::DenyOnly(crate::approvals::device::DenyOnly::RemoteCommand),
            ActRefusal::DenyOnly,
        ),
        (DeviceApproveResult::WrongTag, ActRefusal::FocusClosed),
    ] {
        let r = rig(Egress::Personal);
        *r.target.result.lock().unwrap() = result.clone();
        let d = r.draft(44, DeviceApproveAnswer::AllowOnce);
        r.run(&d);
        // Whatever the broker would say now, this action id was refused.
        *r.target.result.lock().unwrap() = DeviceApproveResult::Applied {
            outcome: "allowed_once".into(),
        };
        r.run(&d);
        assert_eq!(
            r.answers(),
            vec![received(), refused(reason), refused(reason)],
            "{result:?}"
        );
        assert_eq!(r.target.asked.lock().unwrap().len(), 1, "{result:?}");
    }
}

#[test]
fn a_forged_frame_does_not_poison_the_action_id_of_a_genuine_one() {
    let r = rig(Egress::Personal);
    let d = r.draft(45, DeviceApproveAnswer::AllowOnce);
    // Signed by a key that is not the pinned one: refused, and not remembered.
    r.exec.run(DEVICE, &d.sign(&TestKey::new()));
    // The genuine frame with the same action id is taken.
    r.run(&d);
    let answers = r.answers();
    assert_eq!(answers[0], refused(ActRefusal::BadProof));
    assert_eq!(answers.last().map(|a| a.0), Some(ActState::Answered));
    assert_eq!(r.target.asked.lock().unwrap().len(), 1);
}

#[test]
fn a_replay_of_an_answered_action_is_told_its_answer_even_after_the_proof_window() {
    let r = rig(Egress::Personal);
    let d = r.draft(46, DeviceApproveAnswer::AllowOnce);
    r.run(&d);
    r.clock.advance(Duration::from_secs(61));
    r.run(&d);
    let answers = r.answers();
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(
        answers[2],
        (
            ActState::Answered,
            None,
            Some(NAME.into()),
            Some("allow_once".into())
        )
    );
    assert_eq!(r.target.asked.lock().unwrap().len(), 1);
}

/// Take `DEVICE` out of the accepted set; this Mac still knows its key.
fn stop_accepting(r: &Rig) -> Standing {
    *r.target.known.lock().unwrap() = Some(r.key.public());
    r.target
        .standing
        .lock()
        .unwrap()
        .insert(DEVICE.into(), Standing::NotAccepted)
        .unwrap()
}

#[test]
fn a_not_accepted_refusal_is_final_only_for_a_frame_the_known_key_signed() {
    let r = rig(Egress::Personal);
    let accepted = stop_accepting(&r);
    let d = r.draft(60, DeviceApproveAnswer::AllowOnce);
    // A frame with the right ids but another key's signature: refused, and the
    // action id is not burned.
    r.exec.run(DEVICE, &d.sign(&TestKey::new()));
    r.target
        .standing
        .lock()
        .unwrap()
        .insert(DEVICE.into(), accepted.clone());
    r.run(&d);
    assert_eq!(
        r.answers().iter().map(|a| a.0).collect::<Vec<_>>(),
        vec![ActState::Refused, ActState::Received, ActState::Answered],
        "the genuine frame is taken: {:?}",
        r.answers()
    );

    // A frame the known key did sign is final, also once accepted again.
    let r = rig(Egress::Personal);
    let accepted = stop_accepting(&r);
    let d = r.draft(61, DeviceApproveAnswer::AllowOnce);
    r.run(&d);
    r.target
        .standing
        .lock()
        .unwrap()
        .insert(DEVICE.into(), accepted);
    r.run(&d);
    assert_eq!(
        r.answers(),
        vec![
            refused(ActRefusal::NotAccepted),
            refused(ActRefusal::NotAccepted)
        ]
    );
    assert!(r.untouched());
}

#[test]
fn a_rate_limited_refusal_is_final_in_memory_and_survives_a_restart_once_its_line_is_written() {
    let r = rig(Egress::Personal);
    for n in 0..120u32 {
        r.run(&r.draft(1_000 + n, DeviceApproveAnswer::AllowOnce));
    }
    assert_eq!(r.target.asked.lock().unwrap().len(), 120);
    let over = r.draft(2_000, DeviceApproveAnswer::AllowOnce);
    r.run(&over);
    assert_eq!(r.answers().last(), Some(&refused(ActRefusal::RateLimited)));
    // In memory: told the recorded reason again at 61 s, never decided.
    r.clock.advance(Duration::from_secs(61));
    r.run(&over);
    assert_eq!(r.answers().last(), Some(&refused(ActRefusal::RateLimited)));
    assert_eq!(r.target.asked.lock().unwrap().len(), 120);

    // After a restart (the first refusal of a window is always written): the
    // same frame is told the same, still not decided.
    let log2 = Arc::new(ActivityLog::open(
        r._dir.path().join("device-activity.jsonl"),
    ));
    let t2 = target(&log2, &r.key);
    let (exec2, _rx) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
        Arc::clone(&r.clock),
        Arc::clone(&log2),
        Arc::clone(&t2) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec2.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    exec2.run(DEVICE, &over.sign(&r.key));
    let told: Vec<_> = replies
        .lock()
        .unwrap()
        .iter()
        .map(|m| match m {
            ServerMsg::DeviceActResult { state, reason, .. } => (*state, *reason),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        told,
        vec![(ActState::Refused, Some(ActRefusal::RateLimited))]
    );
    assert!(t2.asked.lock().unwrap().is_empty());
}

#[test]
fn a_gate_refusal_is_remembered_across_a_restart_and_the_log_holds_closed_facts_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device-activity.jsonl");
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();
    let d = Draft::new(clock.wall_ms(), 47, DeviceApproveAnswer::AllowOnce);

    // Before the restart: the switch is off, the Allow is refused.
    let log1 = Arc::new(ActivityLog::open(&path));
    let t1 = target(&log1, &key);
    *t1.gate.lock().unwrap() = ApprovalsGate::SwitchedOff;
    let (exec1, _rx) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log1),
        Arc::clone(&t1) as Arc<dyn ActTarget>,
    );
    exec1.run(DEVICE, &d.sign(&key));
    drop(exec1);

    // After it: the daemon reads its log; the switch is on. The same frame is
    // told the recorded refusal and nothing is decided.
    let log2 = Arc::new(ActivityLog::open(&path));
    let t2 = target(&log2, &key);
    let (exec2, _rx2) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log2),
        Arc::clone(&t2) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec2.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    exec2.run(DEVICE, &d.sign(&key));
    let told: Vec<_> = replies
        .lock()
        .unwrap()
        .iter()
        .map(|m| match m {
            ServerMsg::DeviceActResult { state, reason, .. } => (*state, *reason),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        told,
        vec![(ActState::Refused, Some(ActRefusal::ApprovalsOff))],
        "the recorded refusal, after a restart"
    );
    assert!(t2.asked.lock().unwrap().is_empty(), "nothing was decided");

    // What was written down to make that possible is closed facts: the nonce
    // and the digest (which binds the card's text) are in no line.
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(NONCE), "{raw}");
    assert!(!raw.contains(DIGEST), "{raw}");
}

// ═════════════════════════════════════════════════════════════════════════════
// REDD, SEPARATE CHUNK: needs `ActTarget::offered_since` (not in the trait yet)
//
// `fn offered_since(&self, tag: &str, device_id: &str, card_id: &str) -> Option<u64>`
// is the wall-clock ms at which the card was last offered to that device's
// attach while the gate was open (`None`: never offered; the trait default is
// `Some(0)`). The executor refuses an AllowOnce with `signed_at_ms <
// offered_since` as `request_changed`, with no clock-skew tolerance. A Deny
// fails safe and is not held to it.
//
// The module below is switched off with `#[cfg(any())]` so the crate's other
// unit tests compile today. When you add the trait method, DELETE THE
// `#[cfg(any())]` LINE; nothing else in this module needs to change.
// ═════════════════════════════════════════════════════════════════════════════
mod offered_since {
    use super::*;

    /// The suite's target, plus what it says about when the card was offered,
    /// and a record of what it was asked.
    struct Offered {
        inner: Arc<Target>,
        since: Mutex<Option<u64>>,
        asked: Mutex<Vec<(String, String, String)>>,
    }

    impl ActTarget for Offered {
        fn standing(&self, device_id: &str) -> Standing {
            self.inner.standing(device_id)
        }
        fn device_name(&self, device_id: &str) -> Option<String> {
            self.inner.device_name(device_id)
        }
        fn focus_open(&self, tag: &str) -> bool {
            self.inner.focus_open(tag)
        }
        fn device_gate(&self, tag: &str) -> bool {
            self.inner.device_gate(tag)
        }
        fn held_question(&self, tag: &str, tool_use_id: &str) -> Option<HeldQuestion> {
            self.inner.held_question(tag, tool_use_id)
        }
        fn answer_held(
            &self,
            tag: &str,
            tool_use_id: &str,
            answers: Vec<crate::approvals::wire::QuestionAnswer>,
            device_name: &str,
        ) -> DeviceAnswerResult {
            self.inner
                .answer_held(tag, tool_use_id, answers, device_name)
        }
        fn card(&self, tag: &str, turn_id: &str, block_index: u32) -> Option<CardView> {
            self.inner.card(tag, turn_id, block_index)
        }
        fn focus_label(&self, tag: &str) -> Option<String> {
            self.inner.focus_label(tag)
        }
        fn approval_gate(&self, tag: &str, device_id: &str) -> ApprovalsGate {
            self.inner.approval_gate(tag, device_id)
        }
        // Stands in for the broker's own rule (`not_before_ms`: an Allow signed
        // before it is a changed request), so what the executor tells the broker
        // is judged here the way the real one judges it.
        fn approve(&self, req: &DeviceApprove<'_>) -> DeviceApproveResult {
            if req.decision == DeviceDecision::AllowOnce && req.signed_at_ms < req.not_before_ms {
                return DeviceApproveResult::RequestChanged;
            }
            self.inner.approve(req)
        }
        fn audit_refusal(&self, tag: &str, card_id: &str, device_id: &str, reason: ActRefusal) {
            self.inner.audit_refusal(tag, card_id, device_id, reason)
        }
        fn offered_since(&self, tag: &str, device_id: &str, card_id: &str) -> Option<u64> {
            self.asked.lock().unwrap().push((
                tag.to_string(),
                device_id.to_string(),
                card_id.to_string(),
            ));
            *self.since.lock().unwrap()
        }
        fn send(
            &self,
            tag: &str,
            text: &str,
            images: &[crate::ipc::act::images::CheckedImage],
            sender: DeviceSender,
            on_outcome: OutcomeHook,
        ) -> anyhow::Result<()> {
            self.inner.send(tag, text, images, sender, on_outcome)
        }
        fn stop(
            &self,
            tag: &str,
            device_name: &str,
            turn_id: Option<&str>,
        ) -> anyhow::Result<StopResult> {
            self.inner.stop(tag, device_name, turn_id)
        }
    }

    /// The suite's rig over an [`Offered`] target (offered since the epoch
    /// until a test says otherwise).
    fn rig_offered() -> (Rig, Arc<Offered>) {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
        let key = TestKey::new();
        let inner = target(&log, &key);
        let offered = Arc::new(Offered {
            inner: Arc::clone(&inner),
            since: Mutex::new(Some(0)),
            asked: Mutex::new(Vec::new()),
        });
        let clock = Arc::new(ActClock::default());
        let (exec, _rx) = ActExecutor::new(
            HOST.into(),
            Egress::Personal,
            Arc::clone(&clock),
            Arc::clone(&log),
            Arc::clone(&offered) as Arc<dyn ActTarget>,
        );
        let replies = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&replies);
        exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
        let rig = Rig {
            exec,
            target: inner,
            clock,
            log,
            replies,
            key,
            _dir: dir,
        };
        (rig, offered)
    }

    #[test]
    fn an_allow_signed_before_the_card_was_last_offered_is_refused_request_changed_by_the_broker_and_nothing_is_decided(
    ) {
        let (r, offered) = rig_offered();
        let signed_at = r.clock.wall_ms();
        *offered.since.lock().unwrap() = Some(signed_at + 1_000);
        r.run(&Draft::new(signed_at, 50, DeviceApproveAnswer::AllowOnce));
        let answers = r.answers();
        assert_eq!(
            answers.last(),
            Some(&refused(ActRefusal::RequestChanged)),
            "{answers:?}"
        );
        assert!(
            answers.iter().all(|a| a.0 != ActState::Answered),
            "{answers:?}"
        );
        assert!(r.untouched(), "nothing was decided");
        // Audited like every other refusal of an approve: card id and code.
        assert_eq!(
            r.target.audits.lock().unwrap().clone(),
            vec![(
                TAG.to_string(),
                CARD.to_string(),
                ActRefusal::RequestChanged
            )]
        );
    }

    #[test]
    fn there_is_no_clock_skew_tolerance_one_millisecond_before_is_refused_and_the_instant_itself_is_taken(
    ) {
        let (r, offered) = rig_offered();
        let offered_at = r.clock.wall_ms();
        *offered.since.lock().unwrap() = Some(offered_at);
        // One millisecond before the card was offered: refused.
        r.run(&Draft::new(
            offered_at - 1,
            51,
            DeviceApproveAnswer::AllowOnce,
        ));
        assert_eq!(
            r.answers().last(),
            Some(&refused(ActRefusal::RequestChanged))
        );
        assert!(r.untouched());
        // Signed at the instant the card was offered, or after: taken.
        for (n, at) in [(52, offered_at), (53, offered_at + 5)] {
            r.run(&Draft::new(at, n, DeviceApproveAnswer::AllowOnce));
            assert_eq!(r.answers().last().map(|a| a.0), Some(ActState::Answered));
        }
        assert_eq!(r.target.asked.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_deny_signed_before_the_card_was_last_offered_still_reaches_the_broker() {
        // A Deny fails safe: only an Allow is held to the offer.
        let (r, offered) = rig_offered();
        let signed_at = r.clock.wall_ms();
        *offered.since.lock().unwrap() = Some(signed_at + 1_000);
        *r.target.result.lock().unwrap() = DeviceApproveResult::Applied {
            outcome: "denied".into(),
        };
        r.run(&Draft::new(signed_at, 54, DeviceApproveAnswer::Deny));
        assert_eq!(r.answers().last().map(|a| a.0), Some(ActState::Answered));
        assert_eq!(r.target.asked.lock().unwrap()[0].2, DeviceDecision::Deny);
    }

    #[test]
    fn a_card_never_offered_to_the_device_cannot_be_allowed() {
        let (r, offered) = rig_offered();
        *offered.since.lock().unwrap() = None;
        r.run(&r.draft(55, DeviceApproveAnswer::AllowOnce));
        let answers = r.answers();
        assert_eq!(
            answers.last().map(|a| a.0),
            Some(ActState::Refused),
            "{answers:?}"
        );
        assert!(r.untouched(), "the broker was not asked");
    }

    #[test]
    fn the_refusal_for_signing_before_the_offer_is_final_for_the_action_id() {
        let (r, offered) = rig_offered();
        let signed_at = r.clock.wall_ms();
        *offered.since.lock().unwrap() = Some(signed_at + 1_000);
        let d = Draft::new(signed_at, 56, DeviceApproveAnswer::AllowOnce);
        r.run(&d);
        // Whatever the offer says later, this frame was refused: it is told the
        // recorded refusal inside the proof window and after it.
        *offered.since.lock().unwrap() = Some(0);
        r.run(&d);
        r.clock.advance(Duration::from_secs(61));
        r.run(&d);
        let answers = r.answers();
        assert_eq!(answers.last(), Some(&refused(ActRefusal::RequestChanged)));
        assert_eq!(
            answers
                .iter()
                .filter(|a| **a == refused(ActRefusal::RequestChanged))
                .count(),
            3,
            "{answers:?}"
        );
        assert!(r.untouched());
    }

    #[test]
    fn the_executor_asks_about_the_card_the_answer_names_for_the_device_that_signed() {
        let (r, offered) = rig_offered();
        r.run(&r.draft(57, DeviceApproveAnswer::AllowOnce));
        let asked = offered.asked.lock().unwrap().clone();
        assert!(
            asked.contains(&(TAG.to_string(), DEVICE.to_string(), CARD.to_string())),
            "{asked:?}"
        );
    }
}
