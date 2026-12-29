//! Perri from devices, unit by unit, through the public surfaces only: the
//! satellite's executor (`ActExecutor::run`, answers out of its reply sink, a
//! fake `ActTarget` standing in for the gate, the runner and the decision
//! store) and the primary's router (`ActRouter::handle`, a fake `ActHub`, the
//! real host table).
//!
//! Contract under test (`docs/perri-from-devices.md`):
//!
//! * the satellite checks again, on its own record, everything the primary
//!   checked: the signature over its own host name by the pinned key, the
//!   shape, freshness (a decide 60 s, a start 120 s), a watch is `not_act`;
//! * then the one Perri gate, whose every answer is its own refusal, made
//!   before anything is recorded, and final for that action id;
//! * then a durable `received` line, written before the store is asked;
//! * the store's verdict is passed on in its own closed word, and a start's
//!   run id rides on `run_started` / `run_in_progress`;
//! * an action seen before is answered from the record, never run twice; a
//!   restart that finds only `received` answers `lost` and runs nothing;
//! * the primary refuses a watch and an Apple TV `not_act`, a work host
//!   `egress_metadata`, a bad signature `bad_proof`, and a stale one
//!   `expired`, forwarding none of them.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::acceptances::Standing;
use super::activity_log::{ActivityLog, MAX_BYTES};
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::perri::{PerriGate, PerriStartResult};
use super::primary::{ActHub, ActRouter};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::{ActProof, ActRefusal, ActState, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::data::perri_decisions::DeviceAnswerResult as StoreAnswer;
use crate::data::perri_decisions::{Answer, AnsweredBy, AnsweredByKind, DeviceAnswer};
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, ServerMsg};
use crate::ipc::router::Router;
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};
use crate::ipc::uplink_wire::UplinkFrame;

const HOST: &str = "kobe";
const DEVICE: &str = "dev-1";
const NAME: &str = "Rivera iPhone";
const DECISION: &str = "DDDDDDDDDDDDDDDDDDDDDD";
const NONCE: &str = "NNNNNNNNNNNNNNNNNNNNNN";
/// Two well-formed digests (base64url of 32 bytes), standing for a card and a review.
const CARD: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
const REVIEW: &str = "u-fT0uMo4fa_2pIKJoshbR4iv0G9AozfYWK_zSuCYXg";
const RUN: &str = "RRRRRRRRRRRRRRRRRRRRRR";

fn id(n: u32) -> String {
    format!("{n:08x}-3333-4333-8333-333333333333")
}

/// The bytes a device signs, from the wire contract.
fn canonical(kind: &str, host: &str, action_id: &str, created_ms: u64, body: &str) -> Vec<u8> {
    format!(
        "nostromo-act/1\n{kind}\n{DEVICE}\n{host}\nperri\n{action_id}\n{created_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
    )
    .into_bytes()
}

/// A Perri verb, before it is signed.
#[derive(Clone)]
struct Draft {
    kind: &'static str,
    n: u32,
    created_ms: u64,
    /// The host the frame names.
    to: &'static str,
    /// The host the signature names.
    signed_for: &'static str,
    nonce: String,
    answer: Answer,
}

impl Draft {
    fn decide(n: u32, created_ms: u64, answer: Answer) -> Draft {
        Draft {
            kind: "perri_decide",
            n,
            created_ms,
            to: HOST,
            signed_for: HOST,
            nonce: NONCE.into(),
            answer,
        }
    }

    fn start(n: u32, created_ms: u64) -> Draft {
        Draft {
            kind: "perri_start",
            ..Draft::decide(n, created_ms, Answer::Approve)
        }
    }

    fn body(&self) -> String {
        if self.kind == "perri_start" {
            return "perri_start".into();
        }
        format!(
            "{DECISION}\n{CARD}\n{REVIEW}\n{}\n{}",
            self.answer.as_str(),
            self.nonce
        )
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let action_id = id(self.n);
        let sig = key.sign(&canonical(
            self.kind,
            self.signed_for,
            &action_id,
            self.created_ms,
            &self.body(),
        ));
        let proof = ActProof {
            action_id,
            created_at_ms: self.created_ms,
            sig,
        };
        if self.kind == "perri_start" {
            ClientMsg::DeviceActPerriStart {
                host: self.to.into(),
                proof,
            }
        } else {
            ClientMsg::DeviceActPerriDecide {
                host: self.to.into(),
                decision_id: DECISION.into(),
                card_digest: CARD.into(),
                review_digest: REVIEW.into(),
                nonce: self.nonce.clone(),
                answer: self.answer,
                proof,
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the satellite's executor
// ═════════════════════════════════════════════════════════════════════════════

/// One `DeviceAnswer` the store was handed, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    id: String,
    nonce: String,
    card_digest: String,
    review_digest: String,
    answer: Answer,
    signed_at_ms: u64,
    device_name: String,
    /// Did the log already hold this action's `received` line, on disk?
    received_on_disk: bool,
}

struct Target {
    kind: DeviceKind,
    key: PublicKey,
    log_path: PathBuf,
    gate: Mutex<PerriGate>,
    start: Mutex<PerriStartResult>,
    verdict: Mutex<StoreAnswer>,
    starts: Mutex<Vec<String>>,
    asked: Mutex<Vec<Asked>>,
    /// The store call panics (the daemon dies in it).
    die: Mutex<bool>,
}

impl ActTarget for Target {
    fn standing(&self, _device_id: &str) -> Standing {
        Standing::Accepted {
            key: self.key.clone(),
            name: NAME.into(),
            kind: self.kind,
        }
    }

    fn device_name(&self, _device_id: &str) -> Option<String> {
        Some(NAME.into())
    }

    fn focus_open(&self, _tag: &str) -> bool {
        false
    }

    fn focus_label(&self, _tag: &str) -> Option<String> {
        None
    }

    fn device_gate(&self, _tag: &str) -> bool {
        false
    }

    fn held_question(&self, _tag: &str, _tool_use_id: &str) -> Option<HeldQuestion> {
        None
    }

    fn answer_held(
        &self,
        _tag: &str,
        _tool_use_id: &str,
        _answers: Vec<QuestionAnswer>,
        _device_name: &str,
    ) -> DeviceAnswerResult {
        DeviceAnswerResult::NotFound
    }

    fn card(&self, _tag: &str, _turn_id: &str, _block_index: u32) -> Option<CardView> {
        None
    }

    fn perri_gate(&self, _device_id: &str) -> PerriGate {
        *self.gate.lock().unwrap()
    }

    fn perri_start(&self, device_name: &str) -> PerriStartResult {
        self.starts.lock().unwrap().push(device_name.into());
        self.start.lock().unwrap().clone()
    }

    fn perri_decide(&self, req: &DeviceAnswer<'_>) -> StoreAnswer {
        let on_disk = std::fs::read_to_string(&self.log_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<super::ActivityEntry>(l).ok())
            .any(|e| e.result == Some(ActState::Received) && e.action_id.ends_with("3333"));
        self.asked.lock().unwrap().push(Asked {
            id: req.id.into(),
            nonce: req.nonce.into(),
            card_digest: req.card_digest.into(),
            review_digest: req.review_digest.into(),
            answer: req.answer,
            signed_at_ms: req.signed_at_ms,
            device_name: req.device_name.into(),
            received_on_disk: on_disk,
        });
        if *self.die.lock().unwrap() {
            panic!("the daemon died in the store");
        }
        self.verdict.lock().unwrap().clone()
    }

    fn perri_focus_label(&self, _decision_id: &str) -> Option<String> {
        Some("web #7".into())
    }

    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[super::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        anyhow::bail!("a Perri verb sends nothing to a session")
    }

    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        anyhow::bail!("a Perri verb stops nothing")
    }
}

/// `(action id, state, reason, by, choice, run id)`.
type Told = (
    String,
    ActState,
    Option<ActRefusal>,
    Option<String>,
    Option<String>,
    Option<String>,
);

struct Rig {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    dir: tempfile::TempDir,
}

fn rig(kind: DeviceKind) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let log_path = dir.path().join("device-activity.jsonl");
    let target = Arc::new(Target {
        kind,
        key: key.public(),
        log_path,
        gate: Mutex::new(PerriGate::Open),
        start: Mutex::new(PerriStartResult::Started { run_id: RUN.into() }),
        verdict: Mutex::new(StoreAnswer::Accepted),
        starts: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        die: Mutex::new(false),
    });
    rig_over(dir, key, target)
}

fn rig_over(dir: tempfile::TempDir, key: TestKey, target: Arc<Target>) -> Rig {
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(target.log_path.clone(), MAX_BYTES));
    let (exec, _outcomes) = ActExecutor::new(
        HOST.into(),
        Egress::Personal,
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
        dir,
    }
}

impl Rig {
    fn now(&self) -> u64 {
        self.clock.wall_ms()
    }

    fn decide(&self, n: u32, answer: Answer) -> Draft {
        Draft::decide(n, self.now(), answer)
    }

    fn start(&self, n: u32) -> Draft {
        Draft::start(n, self.now())
    }

    fn go(&self, d: &Draft) {
        self.exec.run(DEVICE, &d.sign(&self.key));
    }

    fn take(&self) -> Vec<Told> {
        let out = self
            .replies
            .lock()
            .unwrap()
            .iter()
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    by,
                    choice,
                    run_id,
                    ..
                } => (
                    action_id.clone(),
                    *state,
                    *reason,
                    by.clone(),
                    choice.clone(),
                    run_id.clone(),
                ),
                other => panic!("an answer that is not a DeviceActResult: {other:?}"),
            })
            .collect();
        self.replies.lock().unwrap().clear();
        out
    }

    fn asked(&self) -> Vec<Asked> {
        self.target.asked.lock().unwrap().clone()
    }

    fn starts(&self) -> usize {
        self.target.starts.lock().unwrap().len()
    }

    /// Neither the runner nor the store was asked anything.
    fn untouched(&self) -> bool {
        self.asked().is_empty() && self.starts() == 0
    }

    fn received_lines(&self) -> usize {
        self.log
            .load()
            .iter()
            .filter(|e| e.result == Some(ActState::Received))
            .count()
    }
}

fn refused(n: u32, reason: ActRefusal) -> Told {
    (id(n), ActState::Refused, Some(reason), None, None, None)
}

fn received(n: u32) -> Told {
    (id(n), ActState::Received, None, None, None, None)
}

fn answered(n: u32, choice: &str) -> Told {
    (
        id(n),
        ActState::Answered,
        None,
        Some(NAME.into()),
        Some(choice.into()),
        None,
    )
}

#[test]
fn the_satellite_checks_the_signature_itself_whatever_the_primary_said() {
    let r = rig(DeviceKind::Iphone);
    let other = TestKey::new();
    // Another key, for a decide and a start.
    r.exec
        .run(DEVICE, &r.decide(1, Answer::Approve).sign(&other));
    r.exec.run(DEVICE, &r.start(2).sign(&other));
    // This device's key, signed for another host than this Mac.
    let mut elsewhere = r.decide(3, Answer::Approve);
    elsewhere.signed_for = "sendai";
    r.go(&elsewhere);
    let mut start_elsewhere = r.start(4);
    start_elsewhere.signed_for = "sendai";
    r.go(&start_elsewhere);
    // Signed over other fields than the frame carries.
    let mut other_nonce = r.decide(5, Answer::Approve).sign(&r.key);
    if let ClientMsg::DeviceActPerriDecide { nonce, .. } = &mut other_nonce {
        *nonce = "MMMMMMMMMMMMMMMMMMMMMM".into();
    }
    r.exec.run(DEVICE, &other_nonce);
    let mut other_answer = r.decide(6, Answer::Leave).sign(&r.key);
    if let ClientMsg::DeviceActPerriDecide { answer, .. } = &mut other_answer {
        *answer = Answer::Approve;
    }
    r.exec.run(DEVICE, &other_answer);
    assert_eq!(
        r.take(),
        (1..=6)
            .map(|n| refused(n, ActRefusal::BadProof))
            .collect::<Vec<_>>()
    );
    assert!(r.untouched());
    assert_eq!(r.received_lines(), 0);
}

#[test]
fn a_watch_holding_act_is_refused_not_act_for_both_verbs_and_nothing_is_asked() {
    let r = rig(DeviceKind::Watch);
    r.go(&r.start(1));
    r.go(&r.decide(2, Answer::Leave));
    assert_eq!(
        r.take(),
        vec![
            refused(1, ActRefusal::NotAct),
            refused(2, ActRefusal::NotAct)
        ]
    );
    assert!(r.untouched());
    assert_eq!(r.received_lines(), 0);
    // Refused before the signature was checked: no decision is looked up to
    // label the line.
    assert!(r.log.load().iter().all(|e| e.focus_label.is_none()));
}

#[test]
fn an_iphone_and_an_ipad_are_taken() {
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let r = rig(kind);
        r.go(&r.decide(1, Answer::Leave));
        assert_eq!(
            r.take(),
            vec![received(1), answered(1, "leave")],
            "{kind:?}"
        );
    }
}

#[test]
fn a_decide_is_good_for_60_s_and_a_start_for_120_s_by_this_macs_clock() {
    let r = rig(DeviceKind::Iphone);
    r.clock.advance(Duration::from_secs(600));
    let now = r.now();
    r.go(&Draft::decide(1, now - 61_000, Answer::Leave));
    r.go(&Draft::start(2, now - 121_000));
    r.go(&Draft::decide(3, now + 11_000, Answer::Leave));
    r.go(&Draft::start(4, now + 11_000));
    assert_eq!(
        r.take(),
        vec![
            refused(1, ActRefusal::Expired),
            refused(2, ActRefusal::Expired),
            refused(3, ActRefusal::ClockSkew),
            refused(4, ActRefusal::ClockSkew),
        ]
    );
    assert!(r.untouched());

    r.go(&Draft::decide(5, now - 59_000, Answer::Leave));
    assert_eq!(r.take(), vec![received(5), answered(5, "leave")]);
    r.go(&Draft::start(6, now - 119_000));
    assert_eq!(r.take().last().unwrap().1, ActState::RunStarted);
}

#[test]
fn a_decide_out_of_shape_is_malformed_before_anything_else() {
    let r = rig(DeviceKind::Iphone);
    let mut short = r.decide(1, Answer::Approve);
    short.nonce = "short".into();
    r.go(&short);
    // An answer this build does not know (a crafted `merge`), signed as such.
    let mut unknown = r.decide(2, Answer::Unknown);
    unknown.answer = Answer::Unknown;
    r.go(&unknown);
    assert_eq!(
        r.take(),
        vec![
            refused(1, ActRefusal::Malformed),
            refused(2, ActRefusal::Malformed)
        ]
    );
    assert!(r.untouched());
}

#[test]
fn each_answer_of_the_perri_gate_is_its_own_refusal_before_anything_is_recorded_and_it_is_final() {
    let cases = [
        (PerriGate::NotPersonal, ActRefusal::EgressMetadata),
        (PerriGate::SwitchedOff, ActRefusal::PerriOff),
        (PerriGate::Unavailable, ActRefusal::PerriUnavailable),
        (PerriGate::FocusClosed, ActRefusal::FocusClosed),
        (PerriGate::NotAccepted, ActRefusal::NotAccepted),
    ];
    for (gate, reason) in cases {
        let r = rig(DeviceKind::Iphone);
        *r.target.gate.lock().unwrap() = gate;
        let start = r.start(1);
        let decide = r.decide(2, Answer::Approve);
        r.go(&start);
        r.go(&decide);
        assert_eq!(
            r.take(),
            vec![refused(1, reason), refused(2, reason)],
            "{gate:?}"
        );
        assert!(r.untouched(), "{gate:?}");
        assert_eq!(r.received_lines(), 0, "{gate:?}");

        // The condition clears; the same frames are the same refusal.
        *r.target.gate.lock().unwrap() = PerriGate::Open;
        r.go(&start);
        r.go(&decide);
        assert_eq!(
            r.take(),
            vec![refused(1, reason), refused(2, reason)],
            "{gate:?}: resent"
        );
        assert!(r.untouched(), "{gate:?}: resent");

        // A new id is a new action.
        r.go(&r.decide(3, Answer::Leave));
        assert_eq!(r.take().last().unwrap().1, ActState::Answered, "{gate:?}");
    }
}

#[test]
fn the_store_is_handed_exactly_what_was_signed_after_the_received_line_is_on_disk() {
    let r = rig(DeviceKind::Iphone);
    let d = r.decide(1, Answer::RequestChanges);
    r.go(&d);
    assert_eq!(r.take(), vec![received(1), answered(1, "request_changes")]);
    assert_eq!(
        r.asked(),
        vec![Asked {
            id: DECISION.into(),
            nonce: NONCE.into(),
            card_digest: CARD.into(),
            review_digest: REVIEW.into(),
            answer: Answer::RequestChanges,
            signed_at_ms: d.created_ms,
            device_name: NAME.into(),
            received_on_disk: true,
        }]
    );
    let lines = r.log.load();
    assert_eq!(
        lines.iter().map(|e| (e.kind, e.result)).collect::<Vec<_>>(),
        vec![
            (ActivityKind::RequestedChanges, Some(ActState::Received)),
            (ActivityKind::RequestedChanges, Some(ActState::Answered)),
        ]
    );
    assert!(lines
        .iter()
        .all(|e| e.focus_label.as_deref() == Some("web #7")));
}

#[test]
fn each_verdict_of_the_store_is_told_in_its_own_word() {
    let mac = AnsweredBy {
        kind: AnsweredByKind::Mac,
        name: "desk-mac".into(),
    };
    let cases = [
        (StoreAnswer::NotOpen, Some(ActRefusal::NotOpen)),
        (StoreAnswer::Stale, Some(ActRefusal::DecisionStale)),
        (StoreAnswer::ClockSkew, Some(ActRefusal::ClockSkew)),
        (StoreAnswer::Changed, Some(ActRefusal::DecisionChanged)),
        (StoreAnswer::NotAnswerable, Some(ActRefusal::NotAnswerable)),
        (StoreAnswer::SaveFailed, Some(ActRefusal::PerriUnavailable)),
    ];
    let r = rig(DeviceKind::Iphone);
    for (i, (verdict, reason)) in cases.into_iter().enumerate() {
        let n = i as u32 + 1;
        *r.target.verdict.lock().unwrap() = verdict.clone();
        r.go(&r.decide(n, Answer::Approve));
        assert_eq!(
            r.take(),
            vec![received(n), refused(n, reason.unwrap())],
            "{verdict:?}"
        );
    }
    *r.target.verdict.lock().unwrap() = StoreAnswer::AnsweredElsewhere {
        by: mac,
        answer: Answer::RequestChanges,
    };
    r.go(&r.decide(20, Answer::Approve));
    assert_eq!(
        r.take(),
        vec![
            received(20),
            (
                id(20),
                ActState::AnsweredElsewhere,
                None,
                Some("desk-mac".into()),
                Some("request_changes".into()),
                None
            )
        ]
    );
}

#[test]
fn a_decide_seen_before_is_answered_from_the_record_and_never_asked_twice() {
    let r = rig(DeviceKind::Iphone);
    let d = r.decide(1, Answer::Approve);
    r.go(&d);
    r.take();
    r.go(&d);
    assert_eq!(r.take(), vec![answered(1, "approve")]);
    assert_eq!(r.asked().len(), 1);
}

#[test]
fn a_start_carries_the_run_id_and_a_second_is_in_progress_with_the_same_one() {
    let r = rig(DeviceKind::Iphone);
    let s = r.start(1);
    r.go(&s);
    assert_eq!(
        r.take(),
        vec![
            received(1),
            (
                id(1),
                ActState::RunStarted,
                None,
                None,
                None,
                Some(RUN.into())
            )
        ]
    );
    // The same frame again: the record, with its run id; the runner is not asked.
    r.go(&s);
    assert_eq!(
        r.take(),
        vec![(
            id(1),
            ActState::RunStarted,
            None,
            None,
            None,
            Some(RUN.into())
        )]
    );
    assert_eq!(r.starts(), 1);

    *r.target.start.lock().unwrap() = PerriStartResult::InProgress { run_id: RUN.into() };
    r.go(&r.start(2));
    assert_eq!(
        r.take().last().cloned(),
        Some((
            id(2),
            ActState::RunInProgress,
            None,
            None,
            None,
            Some(RUN.into())
        ))
    );
    *r.target.start.lock().unwrap() = PerriStartResult::Unavailable;
    r.go(&r.start(3));
    assert_eq!(
        r.take().last().cloned(),
        Some(refused(3, ActRefusal::PerriUnavailable))
    );
    assert_eq!(
        *r.target.starts.lock().unwrap(),
        vec![NAME.to_string(); 3],
        "started as the device's name"
    );
    let kinds: Vec<ActivityKind> = r.log.load().iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&ActivityKind::StartedReview), "{kinds:?}");
}

#[test]
fn a_restart_that_finds_only_received_says_lost_and_never_asks_the_store_again() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let target = Arc::new(Target {
        kind: DeviceKind::Iphone,
        key: key.public(),
        log_path: dir.path().join("device-activity.jsonl"),
        gate: Mutex::new(PerriGate::Open),
        start: Mutex::new(PerriStartResult::Unavailable),
        verdict: Mutex::new(StoreAnswer::Accepted),
        starts: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        die: Mutex::new(true),
    });
    let first = rig_over(dir, key, Arc::clone(&target));
    let d = first.decide(1, Answer::Approve);
    let crashed = catch_unwind(AssertUnwindSafe(|| first.go(&d)));
    assert!(crashed.is_err(), "the store call panicked");
    assert_eq!(target.asked.lock().unwrap().len(), 1);
    let Rig { dir, key, .. } = first;

    // The daemon comes back over the same log.
    let target2 = Arc::new(Target {
        kind: DeviceKind::Iphone,
        key: key.public(),
        log_path: target.log_path.clone(),
        gate: Mutex::new(PerriGate::Open),
        start: Mutex::new(PerriStartResult::Unavailable),
        verdict: Mutex::new(StoreAnswer::Accepted),
        starts: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        die: Mutex::new(false),
    });
    let second = rig_over(dir, key, Arc::clone(&target2));
    second.go(&d);
    assert_eq!(
        second.take(),
        vec![(
            id(1),
            ActState::Lost,
            Some(ActRefusal::MayHaveReached),
            None,
            None,
            None
        )]
    );
    assert!(second.untouched(), "never asked again");
    let lost: Vec<_> = second
        .log
        .load()
        .into_iter()
        .filter(|e| e.result == Some(ActState::Lost))
        .collect();
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].kind, ActivityKind::ApprovedPr);
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary's router
// ═════════════════════════════════════════════════════════════════════════════

const WORK: &str = "work-1";

struct Hub {
    router: Router,
    keys: Mutex<HashMap<String, PublicKey>>,
    kind: Mutex<DeviceKind>,
    accepts: Mutex<HashSet<(String, String)>>,
    sent: Mutex<Vec<ServerMsg>>,
}

impl ActHub for Hub {
    fn act_key(&self, device_id: &str) -> Option<PublicKey> {
        self.keys.lock().unwrap().get(device_id).cloned()
    }

    fn device_name(&self, _device_id: &str) -> Option<String> {
        Some(NAME.into())
    }

    fn device_kind(&self, _device_id: &str) -> Option<DeviceKind> {
        Some(*self.kind.lock().unwrap())
    }

    fn host_accepts(&self, host: &str, device_id: &str) -> bool {
        self.accepts
            .lock()
            .unwrap()
            .contains(&(host.to_string(), device_id.to_string()))
    }

    fn router(&self) -> &Router {
        &self.router
    }

    fn send_to_device(&self, _device_id: &str, msg: ServerMsg) {
        self.sent.lock().unwrap().push(msg);
    }

    fn wrist_passed(&self, _d: &str, _h: &str, _c: &str, _g: &str) -> bool {
        false
    }
}

struct Primary {
    router: ActRouter,
    hub: Hub,
    clock: Arc<ActClock>,
    key: TestKey,
    kobe: UnboundedReceiver<UplinkFrame>,
    work: UnboundedReceiver<UplinkFrame>,
    _dir: tempfile::TempDir,
}

fn primary(kind: DeviceKind) -> Primary {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
    let key = TestKey::new();
    let hub = Hub {
        router: Router::new(),
        keys: Mutex::new(HashMap::from([(DEVICE.to_string(), key.public())])),
        kind: Mutex::new(kind),
        accepts: Mutex::new(HashSet::from([
            (HOST.to_string(), DEVICE.to_string()),
            (WORK.to_string(), DEVICE.to_string()),
        ])),
        sent: Mutex::new(Vec::new()),
    };
    let (tx, kobe) = mpsc::unbounded_channel();
    let (tx_w, work) = mpsc::unbounded_channel();
    hub.router.register(HOST, Egress::Personal, tx);
    hub.router.register(WORK, Egress::Work, tx_w);
    Primary {
        router: ActRouter::new(Arc::clone(&clock), log),
        hub,
        clock,
        key,
        kobe,
        work,
        _dir: dir,
    }
}

impl Primary {
    fn go(&self, d: &Draft) {
        self.router.handle(&self.hub, DEVICE, &d.sign(&self.key));
    }

    fn told(&self) -> Vec<(String, ActState, Option<ActRefusal>)> {
        std::mem::take(&mut *self.hub.sent.lock().unwrap())
            .into_iter()
            .filter_map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    ..
                } => Some((action_id, state, reason)),
                _ => None,
            })
            .collect()
    }

    /// How many `act` frames went to either host (drains them).
    fn forwarded(&mut self) -> usize {
        let mut n = 0;
        for rx in [&mut self.kobe, &mut self.work] {
            while let Ok(f) = rx.try_recv() {
                if matches!(f, UplinkFrame::Act { .. }) {
                    n += 1;
                }
            }
        }
        n
    }
}

fn p_refused(n: u32, reason: ActRefusal) -> (String, ActState, Option<ActRefusal>) {
    (id(n), ActState::Refused, Some(reason))
}

#[test]
fn the_primary_refuses_a_watch_and_an_apple_tv_not_act_for_both_verbs_and_forwards_an_iphones() {
    for kind in [DeviceKind::Watch, DeviceKind::AppleTv, DeviceKind::Unknown] {
        let mut p = primary(kind);
        let now = p.clock.wall_ms();
        p.go(&Draft::start(1, now));
        p.go(&Draft::decide(2, now, Answer::Approve));
        assert_eq!(
            p.told(),
            vec![
                p_refused(1, ActRefusal::NotAct),
                p_refused(2, ActRefusal::NotAct)
            ],
            "{kind:?}"
        );
        assert_eq!(p.forwarded(), 0, "{kind:?}");
    }
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let mut p = primary(kind);
        let now = p.clock.wall_ms();
        p.go(&Draft::start(1, now));
        p.go(&Draft::decide(2, now, Answer::Approve));
        assert!(p.told().is_empty(), "{kind:?}");
        assert_eq!(p.forwarded(), 2, "{kind:?}");
    }
}

#[test]
fn the_primary_refuses_a_bad_signature_a_stale_one_and_a_work_host_and_forwards_none() {
    let mut p = primary(DeviceKind::Iphone);
    let now = p.clock.wall_ms();
    let other = TestKey::new();
    p.router.handle(
        &p.hub,
        DEVICE,
        &Draft::decide(1, now, Answer::Approve).sign(&other),
    );
    let mut elsewhere = Draft::start(2, now);
    elsewhere.signed_for = "sendai";
    p.go(&elsewhere);
    p.go(&Draft::decide(3, now - 61_000, Answer::Approve));
    p.go(&Draft::start(4, now - 121_000));
    p.go(&Draft::decide(5, now + 11_000, Answer::Approve));
    let mut work = Draft::decide(6, now, Answer::Approve);
    work.to = WORK;
    work.signed_for = WORK;
    p.go(&work);
    let mut work_start = Draft::start(7, now);
    work_start.to = WORK;
    work_start.signed_for = WORK;
    p.go(&work_start);
    assert_eq!(
        p.told(),
        vec![
            p_refused(1, ActRefusal::BadProof),
            p_refused(2, ActRefusal::BadProof),
            p_refused(3, ActRefusal::Expired),
            p_refused(4, ActRefusal::Expired),
            p_refused(5, ActRefusal::ClockSkew),
            p_refused(6, ActRefusal::EgressMetadata),
            p_refused(7, ActRefusal::EgressMetadata),
        ]
    );
    assert_eq!(p.forwarded(), 0);
    // Within the window: forwarded.
    p.go(&Draft::decide(8, now - 59_000, Answer::Approve));
    p.go(&Draft::start(9, now - 119_000));
    assert_eq!(p.forwarded(), 2);
}

#[test]
fn a_refusal_on_the_primary_is_final_for_that_action_id() {
    let mut p = primary(DeviceKind::Iphone);
    p.hub.accepts.lock().unwrap().clear();
    let now = p.clock.wall_ms();
    let d = Draft::decide(1, now, Answer::Approve);
    let s = Draft::start(2, now);
    p.go(&d);
    p.go(&s);
    assert_eq!(
        p.told(),
        vec![
            p_refused(1, ActRefusal::NotAccepted),
            p_refused(2, ActRefusal::NotAccepted)
        ]
    );
    p.hub
        .accepts
        .lock()
        .unwrap()
        .insert((HOST.to_string(), DEVICE.to_string()));
    p.go(&d);
    p.go(&s);
    assert_eq!(
        p.told(),
        vec![
            p_refused(1, ActRefusal::NotAccepted),
            p_refused(2, ActRefusal::NotAccepted)
        ],
        "resent once the host accepts"
    );
    assert_eq!(p.forwarded(), 0);
}
