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
}

impl ActTarget for Target {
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
