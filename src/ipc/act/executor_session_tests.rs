//! "New sessions from devices", unit by unit: the satellite's executor
//! (`ActExecutor::run`, answers out of its reply sink) over a fake `ActTarget`
//! standing in for the switch, the list of choices and the session starter.
//!
//! Contract under test (`docs/new-session-from-devices.md`), in the order the
//! satellite checks: shape, acceptance, device kind, signature, an action id
//! seen before, freshness (60 s), the switch, its own rate limit (3 a minute,
//! 20 an hour), the choice, a durable `received` line, then the start. One
//! signed create makes at most one session, every refusal of a correctly signed
//! one is final, and the log never holds the label, project, path or model.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::acceptances::Standing;
use super::activity_log::{ActivityLog, MAX_BYTES};
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::session::{SessionChoice, SessionDone, SessionPlan};
use super::{ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, NewSessionGate, ServerMsg};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};
use crate::model::ModelTarget;

const HOST: &str = "mac-b";
const DEVICE: &str = "dev-1";
const NAME: &str = "Rivera iPhone";

#[derive(Clone, Copy, PartialEq)]
enum Accepted {
    Yes,
    No,
    Revoked,
}

#[derive(Clone, Copy, PartialEq)]
enum Starts {
    Succeed,
    Fail,
    /// Keep the `SessionDone` for the test to finish.
    Hold,
    /// Drop it unfinished.
    Abandon,
}

struct Target {
    kind: Mutex<DeviceKind>,
    key: PublicKey,
    accepted: Mutex<Accepted>,
    gate: Mutex<NewSessionGate>,
    /// What planning refuses with; `None`: the choice is on offer.
    refuse_plan: Mutex<Option<ActRefusal>>,
    starts: Mutex<Starts>,
    log_path: PathBuf,
    plans: Mutex<usize>,
    started: Mutex<Vec<SessionPlan>>,
    held: Mutex<Vec<SessionDone>>,
    /// At each start: did the log on disk already hold a `received` line?
    received_on_disk: Mutex<Vec<bool>>,
}

fn entries(path: &Path) -> Vec<ActivityEntry> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("a log line"))
        .collect()
}

impl ActTarget for Target {
    fn standing(&self, _device_id: &str) -> Standing {
        match *self.accepted.lock().unwrap() {
            Accepted::Yes => Standing::Accepted {
                key: self.key.clone(),
                name: NAME.into(),
                kind: *self.kind.lock().unwrap(),
            },
            Accepted::No => Standing::NotAccepted,
            Accepted::Revoked => Standing::Revoked,
        }
    }

    fn known_key(&self, _device_id: &str) -> Option<PublicKey> {
        Some(self.key.clone())
    }

    fn device_name(&self, _device_id: &str) -> Option<String> {
        Some(NAME.into())
    }

    fn sessions_gate(&self, _device_id: &str) -> NewSessionGate {
        *self.gate.lock().unwrap()
    }

    fn plan_session(&self, choice: &SessionChoice<'_>) -> Result<SessionPlan, ActRefusal> {
        let mut plans = self.plans.lock().unwrap();
        *plans += 1;
        if let Some(reason) = *self.refuse_plan.lock().unwrap() {
            return Err(reason);
        }
        Ok(SessionPlan {
            tag: format!("device-{}", *plans),
            agent: choice.agent.into(),
            project: choice.project.map(|p| PathBuf::from("/srv/zroot").join(p)),
            target: choice.model.map(|m| ModelTarget {
                model: m.into(),
                effort: choice.effort.map(str::to_string),
            }),
            label: choice.label.map(str::to_string),
            started_from: choice.device_name.into(),
        })
    }

    fn start_session(&self, plan: SessionPlan, done: SessionDone) {
        let on_disk = entries(&self.log_path)
            .iter()
            .any(|e| e.result == Some(ActState::Received));
        self.received_on_disk.lock().unwrap().push(on_disk);
        let tag = plan.tag.clone();
        self.started.lock().unwrap().push(plan);
        let how = *self.starts.lock().unwrap();
        match how {
            Starts::Succeed => done.finish(Ok(tag)),
            Starts::Fail => done.finish(Err(ActRefusal::StartFailed)),
            Starts::Hold => self.held.lock().unwrap().push(done),
            Starts::Abandon => drop(done),
        }
    }

    // A session_create touches none of the session verbs.
    fn focus_open(&self, _tag: &str) -> bool {
        false
    }

    fn focus_label(&self, _tag: &str) -> Option<String> {
        Some("a label no new-session line may hold".into())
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

    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[super::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        anyhow::bail!("a session_create sends nothing")
    }

    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        anyhow::bail!("a session_create stops nothing")
    }
}

/// A request as the phone holds it before signing.
#[derive(Clone)]
struct Req {
    kind: &'static str,
    tag: &'static str,
    host: &'static str,
    action_id: String,
    created_ms: u64,
    agent: String,
    project: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    label: Option<String>,
}

/// The signed body, written from the contract: agent, project, model, effort,
/// label; absent is `-`, present is its byte length, a colon and the value.
fn body(r: &Req) -> String {
    [
        Some(&r.agent),
        r.project.as_ref(),
        r.model.as_ref(),
        r.effort.as_ref(),
        r.label.as_ref(),
    ]
    .iter()
    .map(|f| match f {
        Some(v) => format!("{}:{v}\n", v.len()),
        None => "-\n".to_string(),
    })
    .collect()
}

fn sign(signed: &Req, key: &TestKey) -> String {
    key.sign(
        format!(
            "nostromo-act/1\n{}\n{DEVICE}\n{}\n{}\n{}\n{}\n{}",
            signed.kind,
            signed.host,
            signed.tag,
            signed.action_id,
            signed.created_ms,
            URL_SAFE_NO_PAD.encode(Sha256::digest(body(signed).as_bytes()))
        )
        .as_bytes(),
    )
}

/// The frame carrying `sent`'s fields with a signature made over `signed`'s.
fn frame(signed: &Req, sent: &Req, key: &TestKey) -> ClientMsg {
    ClientMsg::DeviceActSessionCreate {
        host: sent.host.into(),
        agent: sent.agent.clone(),
        project: sent.project.clone(),
        model: sent.model.clone(),
        effort: sent.effort.clone(),
        label: sent.label.clone(),
        proof: ActProof {
            action_id: sent.action_id.clone(),
            created_at_ms: sent.created_ms,
            sig: sign(signed, key),
        },
        extra: BTreeMap::new(),
    }
}

fn id(n: u32) -> String {
    format!("{n:08x}-4444-4444-8444-444444444444")
}

/// `(action id, state, reason, tag)`.
type Told = (String, ActState, Option<ActRefusal>, Option<String>);

fn received(n: u32) -> Told {
    (id(n), ActState::Received, None, None)
}

fn started(n: u32, tag: &str) -> Told {
    (id(n), ActState::SessionStarted, None, Some(tag.into()))
}

fn refused(n: u32, reason: ActRefusal) -> Told {
    (id(n), ActState::Refused, Some(reason), None)
}

fn lost(n: u32) -> Told {
    (
        id(n),
        ActState::Lost,
        Some(ActRefusal::MayHaveReached),
        None,
    )
}

struct Rig {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    dir: tempfile::TempDir,
}

fn rig() -> Rig {
    rig_with(Egress::Personal)
}

fn rig_with(egress: Egress) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let target = Arc::new(Target {
        kind: Mutex::new(DeviceKind::Iphone),
        key: key.public(),
        accepted: Mutex::new(Accepted::Yes),
        gate: Mutex::new(NewSessionGate::Open),
        refuse_plan: Mutex::new(None),
        starts: Mutex::new(Starts::Succeed),
        log_path: dir.path().join("device-activity.jsonl"),
        plans: Mutex::new(0),
        started: Mutex::default(),
        held: Mutex::default(),
        received_on_disk: Mutex::default(),
    });
    rig_over(egress, dir, key, target)
}

fn rig_over(egress: Egress, dir: tempfile::TempDir, key: TestKey, target: Arc<Target>) -> Rig {
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(target.log_path.clone(), MAX_BYTES));
    let (exec, _outcomes) = ActExecutor::new(
        HOST.into(),
        egress,
        Arc::clone(&clock),
        log,
        Arc::clone(&target) as Arc<dyn ActTarget>,
    );
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&replies);
    exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    Rig {
        exec,
        target,
        clock,
        replies,
        key,
        dir,
    }
}

impl Rig {
    /// The daemon restarts: a new executor over the same log and target.
    fn restart(self) -> Rig {
        rig_over(Egress::Personal, self.dir, self.key, self.target)
    }

    /// A usual request, made now.
    fn req(&self, n: u32) -> Req {
        Req {
            kind: "session_create",
            tag: "new_session",
            host: HOST,
            action_id: id(n),
            created_ms: self.clock.wall_ms(),
            agent: "cody".into(),
            project: Some("blog".into()),
            model: None,
            effort: None,
            label: None,
        }
    }

    fn go(&self, r: &Req) -> Vec<Told> {
        self.run(&frame(r, r, &self.key))
    }

    fn run(&self, msg: &ClientMsg) -> Vec<Told> {
        self.exec.run(DEVICE, msg);
        self.take()
    }

    fn take(&self) -> Vec<Told> {
        std::mem::take(&mut *self.replies.lock().unwrap())
            .into_iter()
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    tag,
                    ..
                } => (action_id, state, reason, tag),
                other => panic!("not a DeviceActResult: {other:?}"),
            })
            .collect()
    }

    fn started(&self) -> Vec<SessionPlan> {
        self.target.started.lock().unwrap().clone()
    }

    fn plans(&self) -> usize {
        *self.target.plans.lock().unwrap()
    }

    fn finish_held(&self, result: Result<String, ActRefusal>) {
        let done = self
            .target
            .held
            .lock()
            .unwrap()
            .pop()
            .expect("a held start");
        done.finish(result);
    }

    fn lines(&self) -> Vec<ActivityEntry> {
        entries(&self.target.log_path)
    }

    fn received_lines(&self) -> usize {
        self.lines()
            .iter()
            .filter(|e| e.result == Some(ActState::Received))
            .count()
    }
}

#[test]
fn a_signed_create_is_acknowledged_then_answered_with_the_new_sessions_tag() {
    let r = rig();
    assert_eq!(r.go(&r.req(1)), [received(1), started(1, "device-1")]);
    assert_eq!(r.started().len(), 1);
    assert!(ActState::SessionStarted.is_terminal());
}

#[test]
fn the_session_is_planned_from_what_was_signed_and_the_macs_own_name_for_the_device() {
    let r = rig();
    let mut req = r.req(1);
    req.model = Some("opus".into());
    req.effort = Some("high".into());
    req.label = Some("fix the footer".into());
    r.go(&req);
    assert_eq!(
        r.started(),
        [SessionPlan {
            tag: "device-1".into(),
            agent: "cody".into(),
            project: Some(PathBuf::from("/srv/zroot/blog")),
            target: Some(ModelTarget {
                model: "opus".into(),
                effort: Some("high".into()),
            }),
            label: Some("fix the footer".into()),
            started_from: NAME.into(),
        }]
    );
}

#[test]
fn the_received_record_is_on_disk_before_the_session_is_started() {
    let r = rig();
    r.go(&r.req(1));
    assert_eq!(*r.target.received_on_disk.lock().unwrap(), [true]);
}

#[test]
fn an_ipad_may_start_a_session() {
    let r = rig();
    *r.target.kind.lock().unwrap() = DeviceKind::Ipad;
    assert_eq!(r.go(&r.req(1)), [received(1), started(1, "device-1")]);
}

#[test]
fn only_an_iphone_or_ipad_may_start_sessions() {
    for kind in [
        DeviceKind::Watch,
        DeviceKind::AppleTv,
        DeviceKind::Satellite,
        DeviceKind::Unknown,
    ] {
        assert!(!kind.rules().may_start_sessions, "{kind:?}");
        let r = rig();
        *r.target.kind.lock().unwrap() = kind;
        assert_eq!(
            r.go(&r.req(1)),
            [refused(1, ActRefusal::KindNotAllowed)],
            "{kind:?}"
        );
        assert_eq!(r.plans(), 0);
        assert!(r.started().is_empty());
    }
    assert!(DeviceKind::Iphone.rules().may_start_sessions);
    assert!(DeviceKind::Ipad.rules().may_start_sessions);
}

#[test]
fn a_work_mac_answers_egress_metadata_and_does_nothing() {
    let r = rig_with(Egress::Work);
    assert_eq!(r.go(&r.req(1)), [refused(1, ActRefusal::EgressMetadata)]);
    assert_eq!(
        (r.plans(), r.started().len(), r.received_lines()),
        (0, 0, 0)
    );
}

#[test]
fn each_closed_gate_has_its_own_refusal_and_nothing_is_planned_or_started() {
    for (gate, reason) in [
        (NewSessionGate::SwitchedOff, ActRefusal::SessionsOff),
        (NewSessionGate::NotAccepted, ActRefusal::NotAccepted),
        (NewSessionGate::NotPersonal, ActRefusal::EgressMetadata),
    ] {
        let r = rig();
        *r.target.gate.lock().unwrap() = gate;
        assert_eq!(r.go(&r.req(1)), [refused(1, reason)], "{gate:?}");
        assert_eq!(
            (r.plans(), r.started().len(), r.received_lines()),
            (0, 0, 0)
        );
    }
}

#[test]
fn a_device_this_mac_has_not_accepted_or_has_revoked_starts_nothing() {
    for (standing, reason) in [
        (Accepted::No, ActRefusal::NotAccepted),
        (Accepted::Revoked, ActRefusal::Revoked),
    ] {
        let r = rig();
        *r.target.accepted.lock().unwrap() = standing;
        assert_eq!(r.go(&r.req(1)), [refused(1, reason)]);
        assert_eq!((r.plans(), r.started().len()), (0, 0));
    }
}

#[test]
fn a_field_the_signature_does_not_cover_makes_the_frame_malformed() {
    let r = rig();
    // Even for a device that is not accepted: the shape is looked at first.
    *r.target.accepted.lock().unwrap() = Accepted::No;
    let mut msg = frame(&r.req(1), &r.req(1), &r.key);
    let ClientMsg::DeviceActSessionCreate { extra, .. } = &mut msg else {
        unreachable!()
    };
    extra.insert("prompt".into(), serde_json::json!("rm everything"));
    assert_eq!(r.run(&msg), [refused(1, ActRefusal::Malformed)]);
    assert!(r.started().is_empty());
}

#[test]
fn a_wire_frame_with_an_unknown_field_is_malformed_and_not_silently_dropped() {
    let r = rig();
    let req = r.req(1);
    let mut json = serde_json::to_value(frame(&req, &req, &r.key)).unwrap();
    json["cwd"] = serde_json::json!("/tmp/elsewhere");
    let msg: ClientMsg = serde_json::from_value(json).unwrap();
    assert_eq!(r.run(&msg), [refused(1, ActRefusal::Malformed)]);
    assert!(r.started().is_empty());
}

#[test]
fn changing_any_one_signed_thing_breaks_the_proof() {
    type Change = (&'static str, fn(&mut Req));
    let changes: [Change; 10] = [
        ("agent", |q| q.agent = "claudia".into()),
        ("project", |q| q.project = Some("shop".into())),
        ("model", |q| q.model = Some("haiku".into())),
        ("effort", |q| q.effort = Some("low".into())),
        ("label", |q| q.label = Some("other".into())),
        ("created_at", |q| q.created_ms += 1),
        ("action_id", |q| q.action_id = id(99)),
        ("host", |q| q.host = "sendai"),
        ("tag", |q| q.tag = "perri"),
        ("kind", |q| q.kind = "perri_start"),
    ];
    for (what, change) in changes {
        let r = rig();
        let mut signed = r.req(1);
        signed.model = Some("opus".into());
        signed.effort = Some("high".into());
        signed.label = Some("footer".into());
        let mut sent = signed.clone();
        // `host`, `tag` and `kind` are not carried as sent: change what was signed.
        match what {
            "host" | "tag" | "kind" => change(&mut signed),
            _ => change(&mut sent),
        }
        let told = r.run(&frame(&signed, &sent, &r.key));
        assert_eq!(told.len(), 1, "{what}: {told:?}");
        assert_eq!(told[0].2, Some(ActRefusal::BadProof), "{what}");
        assert!(r.started().is_empty(), "{what}");
    }
}

#[test]
fn a_field_left_out_and_a_field_sent_empty_are_not_the_same_request() {
    type Field = fn(&mut Req) -> &mut Option<String>;
    let fields: [Field; 4] = [
        |q| &mut q.project,
        |q| &mut q.model,
        |q| &mut q.effort,
        |q| &mut q.label,
    ];
    for field in fields {
        for (was, becomes) in [(None, Some(String::new())), (Some(String::new()), None)] {
            let r = rig();
            let mut signed = r.req(1);
            *field(&mut signed) = was;
            let mut sent = signed.clone();
            *field(&mut sent) = becomes;
            assert_eq!(
                r.run(&frame(&signed, &sent, &r.key)),
                [refused(1, ActRefusal::BadProof)]
            );
        }
    }
}

#[test]
fn a_forged_frame_does_not_use_up_the_action_id() {
    let r = rig();
    let forger = TestKey::new();
    let req = r.req(1);
    assert_eq!(
        r.run(&frame(&req, &req, &forger)),
        [refused(1, ActRefusal::BadProof)]
    );
    assert_eq!(r.go(&req), [received(1), started(1, "device-1")]);
}

#[test]
fn a_request_is_good_for_one_minute_and_not_from_the_future() {
    let r = rig();
    let mut old = r.req(1);
    old.created_ms -= 61_000;
    assert_eq!(r.go(&old), [refused(1, ActRefusal::Expired)]);
    let mut ahead = r.req(2);
    ahead.created_ms += 30_000;
    assert_eq!(r.go(&ahead), [refused(2, ActRefusal::ClockSkew)]);
    assert!(r.started().is_empty());
    let mut recent = r.req(3);
    recent.created_ms -= 45_000;
    assert_eq!(r.go(&recent), [received(3), started(3, "device-1")]);
}

#[test]
fn a_choice_that_is_no_longer_on_offer_is_refused_before_anything_is_recorded_as_received() {
    let r = rig();
    *r.target.refuse_plan.lock().unwrap() = Some(ActRefusal::ChoicesChanged);
    let req = r.req(1);
    assert_eq!(r.go(&req), [refused(1, ActRefusal::ChoicesChanged)]);
    assert!(r.started().is_empty());
    assert_eq!(r.received_lines(), 0);
    // The refusal stands even once the choice is back.
    *r.target.refuse_plan.lock().unwrap() = None;
    assert_eq!(r.go(&req), [refused(1, ActRefusal::ChoicesChanged)]);
    assert!(r.started().is_empty());
}

#[test]
fn a_start_that_fails_is_start_failed_and_a_resend_does_not_try_again() {
    let r = rig();
    *r.target.starts.lock().unwrap() = Starts::Fail;
    let req = r.req(1);
    assert_eq!(
        r.go(&req),
        [received(1), refused(1, ActRefusal::StartFailed)]
    );
    *r.target.starts.lock().unwrap() = Starts::Succeed;
    assert_eq!(r.go(&req), [refused(1, ActRefusal::StartFailed)]);
    assert_eq!(r.started().len(), 1);
}

#[test]
fn the_same_signed_frame_twice_makes_one_session_and_names_it_both_times() {
    let r = rig();
    let req = r.req(1);
    let msg = frame(&req, &req, &r.key);
    r.run(&msg);
    assert_eq!(r.run(&msg), [started(1, "device-1")]);
    assert_eq!(r.started().len(), 1);
}

#[test]
fn a_resend_while_the_session_is_still_starting_does_not_start_another() {
    let r = rig();
    *r.target.starts.lock().unwrap() = Starts::Hold;
    let req = r.req(1);
    assert_eq!(r.go(&req), [received(1)]);
    assert_eq!(r.go(&req), [received(1)]);
    assert_eq!(r.started().len(), 1);
    r.finish_held(Ok("device-1".into()));
    assert_eq!(r.take(), [started(1, "device-1")]);
}

#[test]
fn a_start_abandoned_without_a_result_is_lost_and_never_run_again() {
    let r = rig();
    *r.target.starts.lock().unwrap() = Starts::Abandon;
    let req = r.req(1);
    assert_eq!(r.go(&req), [received(1), lost(1)]);
    *r.target.starts.lock().unwrap() = Starts::Succeed;
    assert_eq!(r.go(&req), [lost(1)]);
    assert_eq!(r.started().len(), 1);
}

#[test]
fn after_a_restart_an_unfinished_create_is_lost_and_never_run_again() {
    let r = rig();
    *r.target.starts.lock().unwrap() = Starts::Hold;
    let req = r.req(1);
    r.go(&req);
    let r = r.restart();
    *r.target.starts.lock().unwrap() = Starts::Succeed;
    assert_eq!(r.go(&req), [lost(1)]);
    assert_eq!(r.started().len(), 1);
}

#[test]
fn after_a_restart_a_finished_create_is_answered_from_the_record() {
    let r = rig();
    let req = r.req(1);
    r.go(&req);
    let r = r.restart();
    assert_eq!(r.go(&req), [started(1, "device-1")]);
    assert_eq!(r.started().len(), 1);
}

#[test]
fn a_refusal_of_a_signed_create_still_stands_after_the_switch_is_turned_on_and_a_restart() {
    let r = rig();
    *r.target.gate.lock().unwrap() = NewSessionGate::SwitchedOff;
    let req = r.req(1);
    assert_eq!(r.go(&req), [refused(1, ActRefusal::SessionsOff)]);
    *r.target.gate.lock().unwrap() = NewSessionGate::Open;
    assert_eq!(r.go(&req), [refused(1, ActRefusal::SessionsOff)]);
    let r = r.restart();
    assert_eq!(r.go(&req), [refused(1, ActRefusal::SessionsOff)]);
    assert!(r.started().is_empty());
}

#[test]
fn restoring_an_acceptance_does_not_let_the_refused_frame_through() {
    let r = rig();
    *r.target.accepted.lock().unwrap() = Accepted::No;
    let req = r.req(1);
    assert_eq!(r.go(&req), [refused(1, ActRefusal::NotAccepted)]);
    *r.target.accepted.lock().unwrap() = Accepted::Yes;
    assert_eq!(r.go(&req), [refused(1, ActRefusal::NotAccepted)]);
    assert!(r.started().is_empty());
}

#[test]
fn a_fourth_create_within_a_minute_is_rate_limited_and_the_limit_recovers() {
    let r = rig();
    for n in 1..=3 {
        assert_eq!(r.go(&r.req(n))[0], received(n));
    }
    let fourth = r.req(4);
    assert_eq!(r.go(&fourth), [refused(4, ActRefusal::RateLimited)]);
    assert_eq!(r.started().len(), 3);
    r.clock.advance(Duration::from_secs(61));
    // Final for that id (not `expired`, and not run now); a new one goes.
    assert_eq!(r.go(&fourth), [refused(4, ActRefusal::RateLimited)]);
    assert_eq!(r.go(&r.req(5))[0], received(5));
    assert_eq!(r.started().len(), 4);
}

#[test]
fn a_twenty_first_create_within_an_hour_is_rate_limited_and_the_limit_recovers() {
    let r = rig();
    for n in 1..=20 {
        assert_eq!(r.go(&r.req(n))[0], received(n), "create {n}");
        if n % 3 == 0 {
            r.clock.advance(Duration::from_secs(61));
        }
    }
    r.clock.advance(Duration::from_secs(61));
    assert_eq!(r.go(&r.req(21)), [refused(21, ActRefusal::RateLimited)]);
    r.clock.advance(Duration::from_secs(3601));
    assert_eq!(r.go(&r.req(22))[0], received(22));
}

#[test]
fn creates_refused_because_the_switch_is_off_do_not_use_up_the_limit() {
    let r = rig();
    *r.target.gate.lock().unwrap() = NewSessionGate::SwitchedOff;
    for n in 1..=5 {
        r.go(&r.req(n));
    }
    *r.target.gate.lock().unwrap() = NewSessionGate::Open;
    for n in 6..=8 {
        assert_eq!(r.go(&r.req(n))[0], received(n));
    }
}

#[test]
fn a_status_read_says_the_session_started() {
    let r = rig();
    r.go(&r.req(1));
    let told = r.run(&ClientMsg::DeviceActStatus {
        host: HOST.into(),
        action_ids: vec![id(1)],
    });
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].1, ActState::SessionStarted);
}

#[test]
fn the_activity_log_says_who_which_agent_and_how_it_ended_and_nothing_typed_or_chosen_beyond_that()
{
    let r = rig();
    let detailed = |r: &Rig, n: u32| {
        let mut q = r.req(n);
        q.project = Some("zed-project".into());
        q.model = Some("zmodel".into());
        q.effort = Some("zeffort".into());
        q.label = Some("zebra-label".into());
        q
    };
    r.go(&detailed(&r, 1));
    *r.target.starts.lock().unwrap() = Starts::Fail;
    r.go(&detailed(&r, 2));
    *r.target.refuse_plan.lock().unwrap() = Some(ActRefusal::ChoicesChanged);
    r.go(&detailed(&r, 3));
    *r.target.gate.lock().unwrap() = NewSessionGate::SwitchedOff;
    r.go(&detailed(&r, 4));

    let raw = std::fs::read_to_string(&r.target.log_path).unwrap();
    for secret in ["zed-project", "zroot", "zmodel", "zeffort", "zebra-label"] {
        assert!(!raw.contains(secret), "{secret} in the log: {raw}");
    }
    let lines = r.lines();
    assert!(lines.iter().all(|e| e.focus_label.is_none()), "{raw}");
    assert!(lines
        .iter()
        .all(|e| e.device_id == DEVICE && e.device_name == NAME));

    let done = lines
        .iter()
        .find(|e| e.result == Some(ActState::SessionStarted))
        .expect("a session_started line");
    assert_eq!(done.kind, ActivityKind::StartedSession);
    assert_eq!(done.agent.as_deref(), Some("cody"));
    assert_eq!(done.tag, "device-1");

    let off = lines
        .iter()
        .find(|e| e.action_id == id(4))
        .expect("the refusal is logged");
    assert_eq!(off.kind, ActivityKind::StartedSession);
    assert_eq!(off.agent.as_deref(), Some("cody"));
    assert_eq!(off.reason, Some(ActRefusal::SessionsOff));

    assert!(lines
        .iter()
        .any(|e| e.action_id == id(2) && e.reason == Some(ActRefusal::StartFailed)));
}
