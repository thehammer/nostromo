//! The executor's handling of a device's `perri_queue`, through its public
//! surface only: a signed frame goes in (`run`), answers come out of the reply
//! sink, and the target (a fake that records what it is asked to apply) is the
//! store.
//!
//! Contract under test (`docs/device-approvals.md`, "`perri_queue`"):
//!
//! * only a daemon that keeps the Perri queue's states runs it; any other
//!   refuses `host_unreachable` and applies nothing;
//! * a watch has no screen to change the queue from: `not_act`;
//! * the store is asked once, for the op signed, as the operator under the
//!   device's visible name, and the answer carries the store's revision;
//! * an action seen before is answered from the record, never applied twice;
//! * every refusal of the store is told in its own closed word, after the
//!   durable `received` record.

use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::acceptances::Standing;
use super::activity_log::{ActivityLog, MAX_BYTES};
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::proof::testing::TestKey;
use super::{ActProof, ActRefusal, ActState, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::data::perri_curation::handle::{Applied, QueueOp, QueueOpError};
use crate::data::perri_curation::{QueueGroup, SetBy};
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, PerriQueueVerb, ServerMsg};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};

const HOST: &str = "example-primary";
const DEVICE: &str = "dev-1";

/// base64url (no padding) of SHA-256, computed outside this crate.
const EMPTY: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
const PARKED: &str = "u-fT0uMo4fa_2pIKJoshbR4iv0G9AozfYWK_zSuCYXg";

fn id(n: u32) -> String {
    format!("{n:08x}-1111-4111-8111-111111111111")
}

/// The bytes a device signs: `"nostromo-act/1\n{kind}\n{device}\n{host}\n{tag}\n{id}\n{ms}\n{b64url sha256(body)}"`.
fn canonical(device: &str, host: &str, action_id: &str, created_ms: u64, body: &str) -> Vec<u8> {
    format!(
        "nostromo-act/1\nperri_queue\n{device}\n{host}\nperri\n{action_id}\n{created_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
    )
    .into_bytes()
}

struct Target {
    standing: Standing,
    here: bool,
    answer: Mutex<Result<Applied, QueueOpError>>,
    applied: Mutex<Vec<(QueueOp, SetBy)>>,
}

impl ActTarget for Target {
    fn standing(&self, _device_id: &str) -> Standing {
        self.standing.clone()
    }

    fn device_name(&self, _device_id: &str) -> Option<String> {
        match &self.standing {
            Standing::Accepted { name, .. } => Some(name.clone()),
            _ => None,
        }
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

    fn perri_queue_here(&self) -> bool {
        self.here
    }

    fn perri_queue(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        self.applied.lock().unwrap().push((op, actor));
        *self.answer.lock().unwrap()
    }

    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[super::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        anyhow::bail!("a perri_queue sends nothing to a session")
    }

    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        anyhow::bail!("a perri_queue stops nothing")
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

/// A device of `kind` named `name`, accepted under a key, on a daemon that does
/// (`here`) or does not keep the queue's states.
fn rig(kind: DeviceKind, name: &str, here: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(
        dir.path().join("device-activity.jsonl"),
        MAX_BYTES,
    ));
    let key = TestKey::new();
    let target = Arc::new(Target {
        standing: Standing::Accepted {
            key: key.public(),
            name: name.into(),
            kind,
        },
        here,
        answer: Mutex::new(Ok(Applied {
            row_group: QueueGroup::Held,
            revision: Some(7),
            changed: true,
        })),
        applied: Mutex::new(Vec::new()),
    });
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
        _dir: dir,
    }
}

impl Rig {
    /// A hold of `example-org/app#7` ("parked"), signed by the accepted key as
    /// action `n`, made now.
    fn hold(&self, n: u32) -> ClientMsg {
        let body = format!("hold\nexample-org/app\n7\n-\n11\n{PARKED}\n{EMPTY}");
        let created = self.clock.wall_ms();
        let action_id = id(n);
        let sig = self
            .key
            .sign(&canonical(DEVICE, HOST, &action_id, created, &body));
        ClientMsg::DeviceActPerriQueue {
            host: HOST.into(),
            op: PerriQueueVerb::Hold,
            repo: "example-org/app".into(),
            number: 7,
            reason: Some("parked".into()),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
            proof: ActProof {
                action_id,
                created_at_ms: created,
                sig,
            },
        }
    }

    /// `(action id, state, reason, revision)` of every answer so far.
    fn answers(&self) -> Vec<(String, ActState, Option<ActRefusal>, Option<u64>)> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    revision,
                    ..
                } => (action_id.clone(), *state, *reason, *revision),
                other => panic!("an answer that is not a DeviceActResult: {other:?}"),
            })
            .collect()
    }

    fn take_answers(&self) -> Vec<(String, ActState, Option<ActRefusal>, Option<u64>)> {
        let answers = self.answers();
        self.replies.lock().unwrap().clear();
        answers
    }

    fn applied(&self) -> Vec<(QueueOp, SetBy)> {
        self.target.applied.lock().unwrap().clone()
    }
}

#[test]
fn a_watch_that_holds_act_is_refused_not_act_and_nothing_is_applied() {
    let r = rig(DeviceKind::Watch, "Apple Watch", true);
    let msg = r.hold(1);
    r.exec.run(DEVICE, &msg);
    assert_eq!(
        r.answers(),
        vec![(id(1), ActState::Refused, Some(ActRefusal::NotAct), None)]
    );
    assert!(r.applied().is_empty());
    assert!(
        r.log
            .load()
            .iter()
            .all(|e| e.result != Some(ActState::Received)),
        "no durable record of it"
    );
}

#[test]
fn an_iphone_and_an_ipad_are_taken() {
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let r = rig(kind, "Rivera iPhone", true);
        let msg = r.hold(1);
        r.exec.run(DEVICE, &msg);
        assert_eq!(
            r.answers().last().map(|a| a.1),
            Some(ActState::Answered),
            "{kind:?}"
        );
    }
}

#[test]
fn a_daemon_that_does_not_keep_the_states_refuses_host_unreachable_whoever_signed_and_applies_nothing(
) {
    let r = rig(DeviceKind::Iphone, "Rivera iPhone", false);
    // A well-signed change, and one signed by nobody's key.
    let good = r.hold(1);
    let forged = {
        let mut m = r.hold(2);
        if let ClientMsg::DeviceActPerriQueue { proof, .. } = &mut m {
            proof.sig = URL_SAFE_NO_PAD.encode([7u8; 70]);
        }
        m
    };
    for (n, msg) in [(1, good), (2, forged)] {
        r.exec.run(DEVICE, &msg);
        assert_eq!(
            r.take_answers(),
            vec![(
                id(n),
                ActState::Refused,
                Some(ActRefusal::HostUnreachable),
                None
            )]
        );
    }
    assert!(r.applied().is_empty());
    assert!(r
        .log
        .load()
        .iter()
        .all(|e| e.result != Some(ActState::Received)));
}

#[test]
fn the_store_is_asked_once_as_the_operator_under_the_devices_name_and_the_answer_carries_its_revision(
) {
    let r = rig(DeviceKind::Iphone, "Rivera iPhone", true);
    let msg = r.hold(1);
    r.exec.run(DEVICE, &msg);
    assert_eq!(
        r.take_answers(),
        vec![
            (id(1), ActState::Received, None, None),
            (id(1), ActState::Answered, None, Some(7)),
        ]
    );
    assert_eq!(
        r.applied(),
        vec![(
            QueueOp::Hold {
                repo: "example-org/app".into(),
                number: 7,
                reason: "parked".into(),
                until: None,
            },
            SetBy::operator("Rivera iPhone"),
        )]
    );

    // The same frame again: the recorded result, nothing applied.
    r.exec.run(DEVICE, &msg);
    assert_eq!(
        r.take_answers(),
        vec![(id(1), ActState::Answered, None, Some(7))]
    );
    assert_eq!(r.applied().len(), 1);

    // The log: a received line and an answered line, both `changed_review_queue`
    // with the closed word, and no more.
    let lines = r.log.load();
    assert_eq!(
        lines.iter().map(|e| e.result).collect::<Vec<_>>(),
        vec![Some(ActState::Received), Some(ActState::Answered)]
    );
    for e in &lines {
        assert_eq!(e.kind, ActivityKind::ChangedReviewQueue);
        assert_eq!(e.op.as_deref(), Some("hold"));
    }
}

#[test]
fn a_replicas_answer_has_no_revision_to_pass_on() {
    let r = rig(DeviceKind::Iphone, "Rivera iPhone", true);
    *r.target.answer.lock().unwrap() = Ok(Applied {
        row_group: QueueGroup::Held,
        revision: None,
        changed: true,
    });
    r.exec.run(DEVICE, &r.hold(1));
    assert_eq!(
        r.answers().last().cloned(),
        Some((id(1), ActState::Answered, None, None))
    );
}

#[test]
fn the_name_it_is_recorded_under_is_one_visible_line_of_at_most_64_characters() {
    let r = rig(DeviceKind::Iphone, "Riv\nera\u{200b} iPhone\u{202e}", true);
    r.exec.run(DEVICE, &r.hold(1));
    assert_eq!(r.applied()[0].1, SetBy::operator("Rivera iPhone"));
    let r = rig(DeviceKind::Iphone, &"é".repeat(70), true);
    r.exec.run(DEVICE, &r.hold(1));
    assert_eq!(r.applied()[0].1, SetBy::operator(&"é".repeat(64)));
}

#[test]
fn each_refusal_of_the_store_is_told_in_its_own_word_after_the_durable_record() {
    let cases = [
        (QueueOpError::NotFound, ActRefusal::NotFound),
        (QueueOpError::HeadUnknown, ActRefusal::NotFound),
        (QueueOpError::NoEffectOnChecks, ActRefusal::NoEffectOnChecks),
        (QueueOpError::PerriOff, ActRefusal::PerriOff),
        (QueueOpError::NotSaved, ActRefusal::PerriOff),
        (
            QueueOpError::PrimaryUnreachable,
            ActRefusal::HostUnreachable,
        ),
        (QueueOpError::NotOnThisMac, ActRefusal::HostUnreachable),
        (
            QueueOpError::InvalidArgs("until_past"),
            ActRefusal::Malformed,
        ),
        (
            QueueOpError::InvalidArgs("reason_too_long"),
            ActRefusal::TooLong,
        ),
    ];
    let r = rig(DeviceKind::Iphone, "Rivera iPhone", true);
    for (i, (error, told)) in cases.into_iter().enumerate() {
        *r.target.answer.lock().unwrap() = Err(error);
        let n = i as u32 + 1;
        r.exec.run(DEVICE, &r.hold(n));
        assert_eq!(
            r.take_answers(),
            vec![
                (id(n), ActState::Received, None, None),
                (id(n), ActState::Refused, Some(told), None),
            ],
            "{error:?}"
        );
    }
    // Refused, recorded and logged with its closed word; the reason a line
    // carries is the one the device was told.
    let refused: Vec<_> = r
        .log
        .load()
        .into_iter()
        .filter(|e| e.result == Some(ActState::Refused))
        .collect();
    assert!(!refused.is_empty());
    for e in refused {
        assert_eq!(e.op.as_deref(), Some("hold"), "{e:?}");
    }
}
