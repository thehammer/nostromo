//! Perri's auto mode from a device, unit by unit, through the public surfaces
//! only: the satellite's executor (`ActExecutor::run`, answers out of its reply
//! sink, a fake `ActTarget` standing in for the gate and the permission) and the
//! primary's router (`ActRouter::handle`, a fake `ActHub`, the real host table).
//!
//! Contract under test:
//!
//! * an arm and a keep-on are signed, for a personal host, from an iPhone or
//!   iPad, good for 60 s, and refused in one fixed order;
//! * they are recorded `received`, on disk, before the permission is asked, and
//!   the same action again is answered from the record: one signature is one
//!   transition, and its refusal is final;
//! * the off needs no proof, no acceptance, no freshness and no allowance, on a
//!   personal and a work host alike; the same action again is told what the first
//!   came to, so a late copy never turns off a permission given since;
//! * a work host takes a decide and the off, and nothing else;
//! * the name an off is recorded under is the primary's own record of the
//!   device, never the device's word.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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
use super::perri::PerriGate;
use super::primary::{ActHub, ActReplyDrop, ActRouter, LocalAutoOff};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::{ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, ServerMsg};
use crate::ipc::router::{Router, SatelliteRecord};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};
use crate::ipc::uplink_wire::UplinkFrame;
use crate::perri_auto::AutoOp;

const HOST: &str = "mac-b";
const WORK: &str = "work-1";
const DEVICE: &str = "dev-1";
const NAME: &str = "Sample iPhone";
/// A well-formed scope digest (base64url of 32 bytes).
const SCOPE: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
const OTHER_SCOPE: &str = "u-fT0uMo4fa_2pIKJoshbR4iv0G9AozfYWK_zSuCYXg";

fn id(n: u32) -> String {
    format!("{n:08x}-4444-4444-8444-444444444444")
}

/// An arm or a keep-on, before it is signed. What the frame says and what was
/// signed are apart, so a test can make them differ.
#[derive(Clone)]
struct Draft {
    n: u32,
    created_ms: u64,
    to: &'static str,
    op: AutoOp,
    digest: String,
    extra: bool,
    signed_for: &'static str,
    signed_body: Option<String>,
    signed_kind: &'static str,
}

impl Draft {
    fn new(op: AutoOp, n: u32, created_ms: u64) -> Draft {
        Draft {
            n,
            created_ms,
            to: HOST,
            op,
            digest: SCOPE.into(),
            extra: false,
            signed_for: HOST,
            signed_body: None,
            signed_kind: "perri_auto",
        }
    }

    fn at(mut self, host: &'static str) -> Draft {
        self.to = host;
        self.signed_for = host;
        self
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let action_id = id(self.n);
        let body = self
            .signed_body
            .clone()
            .unwrap_or_else(|| format!("{}\n{}", self.op.as_str(), self.digest));
        // The bytes a device signs, from the wire contract.
        let bytes = format!(
            "nostromo-act/1\n{}\n{DEVICE}\n{}\nperri\n{action_id}\n{}\n{}",
            self.signed_kind,
            self.signed_for,
            self.created_ms,
            URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
        );
        let mut extra = std::collections::BTreeMap::new();
        if self.extra {
            extra.insert("rules_version".to_string(), serde_json::json!(2));
        }
        ClientMsg::DeviceActPerriAuto {
            host: self.to.into(),
            op: self.op,
            scope_digest: self.digest.clone(),
            proof: ActProof {
                action_id,
                created_at_ms: self.created_ms,
                sig: key.sign(bytes.as_bytes()),
            },
            extra,
        }
    }
}

fn off(host: &str, n: u32, name: Option<&str>) -> ClientMsg {
    ClientMsg::DevicePerriAutoOff {
        host: host.into(),
        action_id: id(n),
        device_name: name.map(str::to_owned),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the satellite's executor
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stands {
    Accepted,
    NotAccepted,
    Revoked,
}

/// One transition the permission was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    op: AutoOp,
    digest: String,
    name: String,
    /// Did the log already hold a `received` line, on disk?
    received_on_disk: bool,
}

struct Target {
    kind: DeviceKind,
    key: PublicKey,
    log_path: PathBuf,
    stands: Mutex<Stands>,
    gate: Mutex<PerriGate>,
    /// What the permission says to an arm.
    verdict: Mutex<Result<(), ActRefusal>>,
    /// The off cannot be saved.
    off_fails: AtomicBool,
    die: AtomicBool,
    /// The permission itself.
    on: AtomicBool,
    asked: Mutex<Vec<Asked>>,
    offs: Mutex<Vec<String>>,
}

impl Target {
    fn new(kind: DeviceKind, key: PublicKey, log_path: PathBuf) -> Arc<Target> {
        Arc::new(Target {
            kind,
            key,
            log_path,
            stands: Mutex::new(Stands::Accepted),
            gate: Mutex::new(PerriGate::Open),
            verdict: Mutex::new(Ok(())),
            off_fails: AtomicBool::new(false),
            die: AtomicBool::new(false),
            on: AtomicBool::new(false),
            asked: Mutex::new(Vec::new()),
            offs: Mutex::new(Vec::new()),
        })
    }
}

impl ActTarget for Target {
    fn standing(&self, _device_id: &str) -> Standing {
        match *self.stands.lock().unwrap() {
            Stands::Accepted => Standing::Accepted {
                key: self.key.clone(),
                name: NAME.into(),
                kind: self.kind,
            },
            Stands::NotAccepted => Standing::NotAccepted,
            Stands::Revoked => Standing::Revoked,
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

    fn perri_auto_arm(
        &self,
        op: AutoOp,
        scope_digest: &str,
        device_name: &str,
    ) -> Result<(), ActRefusal> {
        let received_on_disk = std::fs::read_to_string(&self.log_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<ActivityEntry>(l).ok())
            .any(|e| e.result == Some(ActState::Received));
        self.asked.lock().unwrap().push(Asked {
            op,
            digest: scope_digest.into(),
            name: device_name.into(),
            received_on_disk,
        });
        if self.die.load(Ordering::SeqCst) {
            panic!("the daemon died in the permission");
        }
        let verdict = *self.verdict.lock().unwrap();
        if verdict.is_ok() {
            self.on.store(true, Ordering::SeqCst);
        }
        verdict
    }

    fn perri_auto_off(&self, device_name: &str) -> Result<bool, ActRefusal> {
        self.offs.lock().unwrap().push(device_name.into());
        if self.off_fails.load(Ordering::SeqCst) {
            return Err(ActRefusal::AutoUnavailable);
        }
        Ok(self.on.swap(false, Ordering::SeqCst))
    }

    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[super::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        anyhow::bail!("auto mode sends nothing to a session")
    }

    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        anyhow::bail!("auto mode stops nothing")
    }
}

/// `(action id, state, reason, by, choice)`.
type Told = (
    String,
    ActState,
    Option<ActRefusal>,
    Option<String>,
    Option<String>,
);

fn told(m: &ServerMsg) -> Told {
    match m {
        ServerMsg::DeviceActResult {
            action_id,
            state,
            reason,
            by,
            choice,
            ..
        } => (
            action_id.clone(),
            *state,
            *reason,
            by.clone(),
            choice.clone(),
        ),
        other => panic!("an answer that is not a DeviceActResult: {other:?}"),
    }
}

fn refused(n: u32, reason: ActRefusal) -> Told {
    (id(n), ActState::Refused, Some(reason), None, None)
}

fn received(n: u32) -> Told {
    (id(n), ActState::Received, None, None, None)
}

fn answered(n: u32, by: &str, choice: &str) -> Told {
    (
        id(n),
        ActState::Answered,
        None,
        Some(by.into()),
        Some(choice.into()),
    )
}

struct Rig {
    exec: Arc<ActExecutor>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    dir: tempfile::TempDir,
}

fn rig_over(dir: tempfile::TempDir, key: TestKey, target: Arc<Target>, egress: Egress) -> Rig {
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(target.log_path.clone(), MAX_BYTES));
    let (exec, _outcomes) = ActExecutor::new(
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
        dir,
    }
}

fn rig_of(kind: DeviceKind, egress: Egress) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let target = Target::new(kind, key.public(), dir.path().join("device-activity.jsonl"));
    rig_over(dir, key, target, egress)
}

fn rig() -> Rig {
    rig_of(DeviceKind::Iphone, Egress::Personal)
}

impl Rig {
    fn now(&self) -> u64 {
        self.clock.wall_ms()
    }

    /// Tapped a moment after whatever came before (the device's own allowance
    /// is spaced in seconds, and is not what these tests are about).
    fn arm(&self, n: u32) -> Draft {
        self.clock.advance(Duration::from_secs(5));
        Draft::new(AutoOp::Arm, n, self.now())
    }

    fn keep_on(&self, n: u32) -> Draft {
        self.clock.advance(Duration::from_secs(5));
        Draft::new(AutoOp::Reconfirm, n, self.now())
    }

    fn go(&self, d: &Draft) -> Vec<Told> {
        self.run(&d.sign(&self.key))
    }

    fn run(&self, msg: &ClientMsg) -> Vec<Told> {
        self.run_as(DEVICE, msg)
    }

    fn run_as(&self, device: &str, msg: &ClientMsg) -> Vec<Told> {
        self.exec.run(device, msg);
        std::mem::take(&mut *self.replies.lock().unwrap())
            .iter()
            .map(told)
            .collect()
    }

    fn asked(&self) -> Vec<Asked> {
        self.target.asked.lock().unwrap().clone()
    }

    fn offs(&self) -> Vec<String> {
        self.target.offs.lock().unwrap().clone()
    }

    fn is_on(&self) -> bool {
        self.target.on.load(Ordering::SeqCst)
    }

    /// The permission was asked nothing and nothing was recorded as received.
    fn assert_untouched(&self, what: &str) {
        assert!(self.asked().is_empty() && self.offs().is_empty(), "{what}");
        assert!(
            !self
                .log
                .load()
                .iter()
                .any(|e| e.result == Some(ActState::Received)),
            "{what}: recorded as received"
        );
    }

    fn lines(&self) -> Vec<(ActivityKind, Option<ActState>)> {
        self.log.load().iter().map(|e| (e.kind, e.result)).collect()
    }
}

// ── arm and keep-on ──────────────────────────────────────────────────────────

#[test]
fn an_arm_and_a_keep_on_reach_the_permission_as_signed_after_the_received_line_is_on_disk() {
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        for (op, choice, line) in [
            (AutoOp::Arm, "on", ActivityKind::AutoModeOn),
            (
                AutoOp::Reconfirm,
                "reconfirmed",
                ActivityKind::AutoModeReconfirmed,
            ),
        ] {
            let r = rig_of(kind, Egress::Personal);
            let told = r.go(&Draft::new(op, 1, r.now()));
            assert_eq!(told, [received(1), answered(1, NAME, choice)], "{kind:?}");
            assert_eq!(
                r.asked(),
                [Asked {
                    op,
                    digest: SCOPE.into(),
                    name: NAME.into(),
                    received_on_disk: true,
                }]
            );
            assert_eq!(
                r.lines(),
                [
                    (line, Some(ActState::Received)),
                    (line, Some(ActState::Answered))
                ]
            );
        }
    }
}

#[test]
fn the_satellite_checks_the_signature_itself_over_every_field_of_the_frame() {
    let r = rig();
    let other = TestKey::new();
    let told = r.run(&r.arm(1).sign(&other));
    assert_eq!(told, [refused(1, ActRefusal::BadProof)], "another key");
    let signed_as = |n, f: &dyn Fn(&mut Draft)| {
        let mut d = r.arm(n);
        f(&mut d);
        d
    };
    let cases: [(&str, Draft); 5] = [
        ("another host", signed_as(2, &|d| d.signed_for = "mac-c")),
        (
            "a keep-on",
            signed_as(3, &|d| d.signed_body = Some(format!("reconfirm\n{SCOPE}"))),
        ),
        (
            "another digest",
            signed_as(4, &|d| d.signed_body = Some(format!("arm\n{OTHER_SCOPE}"))),
        ),
        (
            "another verb",
            signed_as(5, &|d| d.signed_kind = "perri_start"),
        ),
        (
            "a frame for another host, sent here",
            signed_as(6, &|d| {
                d.to = "mac-c";
                d.signed_for = "mac-c";
            }),
        ),
    ];
    for (what, d) in cases {
        assert_eq!(r.go(&d), [refused(d.n, ActRefusal::BadProof)], "{what}");
    }
    r.assert_untouched("a bad signature");
}

#[test]
fn an_arm_is_good_for_60_s_by_this_macs_clock() {
    let r = rig();
    r.clock.advance(Duration::from_secs(600));
    let now = r.now();
    for (n, op) in [(1, AutoOp::Arm), (2, AutoOp::Reconfirm)] {
        let stale = Draft::new(op, n, now - 61_000);
        assert_eq!(r.go(&stale), [refused(n, ActRefusal::Expired)]);
        let ahead = Draft::new(op, n + 10, now + 11_000);
        assert_eq!(r.go(&ahead), [refused(n + 10, ActRefusal::ClockSkew)]);
    }
    r.assert_untouched("stale");
    let good = Draft::new(AutoOp::Arm, 20, now - 58_000);
    assert_eq!(r.go(&good), [received(20), answered(20, NAME, "on")]);
}

#[test]
fn an_arm_out_of_shape_is_malformed() {
    let r = rig();
    let shaped = |n, f: &dyn Fn(&mut Draft)| {
        let mut d = r.arm(n);
        f(&mut d);
        d
    };
    let cases = [
        ("an op this build does not know", {
            shaped(1, &|d| d.op = AutoOp::Unknown)
        }),
        (
            "a short digest",
            shaped(2, &|d| d.digest = SCOPE[..42].into()),
        ),
        ("no digest", shaped(3, &|d| d.digest = String::new())),
        (
            "a digest that is not base64url",
            shaped(4, &|d| d.digest = format!("{}/", &SCOPE[..42])),
        ),
        (
            "a field the signature does not cover",
            shaped(5, &|d| d.extra = true),
        ),
    ];
    for (what, d) in cases {
        assert_eq!(r.go(&d), [refused(d.n, ActRefusal::Malformed)], "{what}");
    }
    r.assert_untouched("malformed");
}

/// Each frame fails its own check and every later one, so its code shows which
/// came first.
#[test]
fn an_arm_is_checked_shape_acceptance_kind_signature_freshness_gate_in_that_order() {
    let r = rig_of(DeviceKind::Watch, Egress::Personal);
    r.clock.advance(Duration::from_secs(600));
    *r.target.stands.lock().unwrap() = Stands::NotAccepted;
    *r.target.gate.lock().unwrap() = PerriGate::SwitchedOff;
    let mut d = Draft::new(AutoOp::Arm, 1, r.now() - 61_000);
    d.signed_for = "mac-c";
    d.digest = "short".into();
    assert_eq!(r.go(&d), [refused(1, ActRefusal::Malformed)]);
    (d.n, d.digest) = (2, SCOPE.into());
    assert_eq!(r.go(&d), [refused(2, ActRefusal::NotAccepted)]);
    *r.target.stands.lock().unwrap() = Stands::Revoked;
    d.n = 3;
    assert_eq!(r.go(&d), [refused(3, ActRefusal::Revoked)]);
    *r.target.stands.lock().unwrap() = Stands::Accepted;
    d.n = 4;
    assert_eq!(r.go(&d), [refused(4, ActRefusal::KindNotAllowed)]);
    r.assert_untouched("a watch");

    let r = rig();
    r.clock.advance(Duration::from_secs(600));
    *r.target.gate.lock().unwrap() = PerriGate::SwitchedOff;
    d.created_ms = r.now() - 61_000;
    d.n = 5;
    assert_eq!(r.go(&d), [refused(5, ActRefusal::BadProof)]);
    d.n = 6;
    d.signed_for = HOST;
    assert_eq!(r.go(&d), [refused(6, ActRefusal::Expired)]);
    let d = r.arm(7);
    assert_eq!(r.go(&d), [refused(7, ActRefusal::PerriOff)]);
    r.assert_untouched("an iPhone");
}

#[test]
fn only_an_iphone_or_an_ipad_may_give_the_permission() {
    for kind in [DeviceKind::Watch, DeviceKind::AppleTv, DeviceKind::Unknown] {
        let r = rig_of(kind, Egress::Personal);
        assert_eq!(r.go(&r.arm(1)), [refused(1, ActRefusal::KindNotAllowed)]);
        assert_eq!(
            r.go(&r.keep_on(2)),
            [refused(2, ActRefusal::KindNotAllowed)]
        );
        r.assert_untouched(&format!("{kind:?}"));
    }
}

#[test]
fn each_answer_of_the_perri_gate_is_its_own_refusal_before_anything_is_recorded_and_it_is_final() {
    for (gate, reason) in [
        (PerriGate::NotPersonal, ActRefusal::EgressMetadata),
        (PerriGate::SwitchedOff, ActRefusal::PerriOff),
        (PerriGate::Unavailable, ActRefusal::PerriUnavailable),
        (PerriGate::NotAccepted, ActRefusal::NotAccepted),
    ] {
        let r = rig();
        *r.target.gate.lock().unwrap() = gate;
        let d = r.arm(1);
        assert_eq!(r.go(&d), [refused(1, reason)], "{gate:?}");
        *r.target.gate.lock().unwrap() = PerriGate::Open;
        assert_eq!(r.go(&d), [refused(1, reason)], "{gate:?}: resent");
        r.assert_untouched(&format!("{gate:?}"));
    }
}

#[test]
fn each_no_of_the_permission_is_told_in_its_own_word_and_is_final() {
    let r = rig();
    for (i, reason) in [
        ActRefusal::AutoUnavailable,
        ActRefusal::ScopeChanged,
        ActRefusal::NotConfiguredAtMac,
        ActRefusal::NotOpen,
    ]
    .into_iter()
    .enumerate()
    {
        let n = i as u32 + 1;
        *r.target.verdict.lock().unwrap() = Err(reason);
        let d = r.keep_on(n);
        assert_eq!(r.go(&d), [received(n), refused(n, reason)]);
        // It would be allowed now; that signature was already answered.
        *r.target.verdict.lock().unwrap() = Ok(());
        assert_eq!(r.go(&d), [refused(n, reason)], "{reason:?}: resent");
        assert_eq!(r.asked().len(), n as usize, "asked once each");
    }
    assert!(!r.is_on());
}

#[test]
fn one_signature_is_one_transition_however_often_and_however_late_it_comes() {
    let r = rig();
    let d = r.arm(1);
    assert_eq!(r.go(&d), [received(1), answered(1, NAME, "on")]);
    assert_eq!(r.go(&d), [answered(1, NAME, "on")]);
    // Turned off since: the old arm does not turn it on again, within its
    // minute or after it.
    r.run(&off(HOST, 2, Some(NAME)));
    assert!(!r.is_on());
    assert_eq!(r.go(&d), [answered(1, NAME, "on")]);
    r.clock.advance(Duration::from_secs(120));
    assert_eq!(r.go(&d), [answered(1, NAME, "on")]);
    assert!(!r.is_on());
    assert_eq!(r.asked().len(), 1);
}

#[test]
fn an_arm_received_before_a_restart_is_lost_and_never_run_again() {
    let first = rig();
    first.target.die.store(true, Ordering::SeqCst);
    let d = first.arm(1);
    assert!(catch_unwind(AssertUnwindSafe(|| first.go(&d))).is_err());
    assert_eq!(first.asked().len(), 1);
    let Rig {
        dir, key, target, ..
    } = first;

    let again = Target::new(DeviceKind::Iphone, key.public(), target.log_path.clone());
    let second = rig_over(dir, key, again, Egress::Personal);
    assert_eq!(
        second.go(&d),
        [(
            id(1),
            ActState::Lost,
            Some(ActRefusal::MayHaveReached),
            None,
            None
        )]
    );
    assert!(second.asked().is_empty() && !second.is_on());
}

#[test]
fn an_arm_answered_before_a_restart_is_answered_from_the_log() {
    let first = rig();
    let d = first.arm(1);
    first.go(&d);
    let Rig {
        dir, key, target, ..
    } = first;
    let again = Target::new(DeviceKind::Iphone, key.public(), target.log_path.clone());
    let second = rig_over(dir, key, again, Egress::Personal);
    let told = second.go(&d);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].1, ActState::Answered);
    assert!(second.asked().is_empty() && !second.is_on());
}

// ── off ──────────────────────────────────────────────────────────────────────

#[test]
fn an_off_needs_no_acceptance_no_gate_and_no_kind_here_on_a_personal_or_a_work_mac() {
    for egress in [Egress::Personal, Egress::Work] {
        for stands in [Stands::Accepted, Stands::NotAccepted, Stands::Revoked] {
            let r = rig_of(DeviceKind::Iphone, egress);
            r.target.on.store(true, Ordering::SeqCst);
            *r.target.stands.lock().unwrap() = stands;
            *r.target.gate.lock().unwrap() = PerriGate::SwitchedOff;
            let told = r.run(&off(HOST, 1, Some("Sample iPad")));
            assert_eq!(told, [answered(1, "Sample iPad", "off")]);
            assert!(!r.is_on(), "{egress:?} {stands:?}");
            assert_eq!(r.offs(), ["Sample iPad"]);
            let lines = r.log.load();
            assert_eq!(lines.len(), 1, "one line, not a received and a result");
            assert_eq!(lines[0].kind, ActivityKind::AutoModeOff);
            assert_eq!(lines[0].result, Some(ActState::Answered));
            assert_eq!(lines[0].device_name, "Sample iPad");
        }
    }
}

#[test]
fn an_off_when_it_is_off_already_is_answered_off_and_writes_no_line() {
    let r = rig();
    for n in 1..=300 {
        assert_eq!(
            r.run(&off(HOST, n, Some(NAME))),
            [answered(n, NAME, "off")],
            "however many"
        );
    }
    assert!(r.log.load().is_empty());
}

#[test]
fn a_late_copy_of_an_off_does_not_turn_off_a_permission_given_since() {
    let r = rig();
    r.go(&r.arm(1));
    let old = off(HOST, 2, Some(NAME));
    r.run(&old);
    assert!(!r.is_on());
    r.go(&r.arm(3));
    assert!(r.is_on());
    assert_eq!(r.run(&old), [answered(2, NAME, "off")], "what it came to");
    assert!(r.is_on(), "the later permission stands");
    assert_eq!(r.offs().len(), 1);
    // A new off is a new act.
    r.run(&off(HOST, 4, Some(NAME)));
    assert!(!r.is_on());
    // The ids are each device's own.
    r.go(&r.arm(5));
    r.run_as("dev-2", &off(HOST, 4, Some("Sample iPad")));
    assert!(!r.is_on());
}

#[test]
fn an_off_that_could_not_be_saved_is_refused_and_the_same_one_is_tried_again() {
    let r = rig();
    r.target.on.store(true, Ordering::SeqCst);
    r.target.off_fails.store(true, Ordering::SeqCst);
    let msg = off(HOST, 1, Some(NAME));
    assert_eq!(r.run(&msg), [refused(1, ActRefusal::AutoUnavailable)]);
    r.target.off_fails.store(false, Ordering::SeqCst);
    assert_eq!(r.run(&msg), [answered(1, NAME, "off")]);
    assert!(!r.is_on());
}

/// `answered off` must mean that it is off. An off that borrows the id of an arm
/// may be refused or may turn it off, but may not be answered from the arm's
/// record.
#[test]
fn an_off_with_the_action_id_of_an_arm_is_never_told_off_while_it_is_still_on() {
    let r = rig();
    r.go(&r.arm(1));
    let told = r.run(&off(HOST, 1, Some(NAME)));
    let said_off = told
        .iter()
        .any(|t| t.1 == ActState::Answered && t.4.as_deref() == Some("off"));
    assert!(
        !(said_off && r.is_on()),
        "told {told:?}, and auto mode is still on"
    );
}

#[test]
fn an_off_for_another_mac_or_with_no_action_id_turns_nothing_off() {
    let r = rig();
    r.target.on.store(true, Ordering::SeqCst);
    let told = r.run(&off("mac-c", 1, Some(NAME)));
    assert_eq!(told, [refused(1, ActRefusal::Malformed)]);
    let told = r.run(&ClientMsg::DevicePerriAutoOff {
        host: HOST.into(),
        action_id: "nonsense".into(),
        device_name: Some(NAME.into()),
    });
    assert_eq!(told[0].2, Some(ActRefusal::Malformed));
    assert!(r.is_on() && r.offs().is_empty());
}

#[test]
fn an_off_spends_nothing_of_the_devices_allowance() {
    let r = rig();
    for n in 100..300 {
        r.run(&off(HOST, n, Some(NAME)));
    }
    assert_eq!(r.go(&r.arm(1)), [received(1), answered(1, NAME, "on")]);
}

#[test]
fn a_work_mac_drops_and_counts_an_arm_and_a_keep_on_and_says_nothing() {
    let r = rig_of(DeviceKind::Iphone, Egress::Work);
    r.go(&r.arm(1));
    let before = r.exec.work_drops();
    assert_eq!(before, 1);
    assert_eq!(r.go(&r.keep_on(2)), []);
    assert_eq!(r.exec.work_drops(), 2);
    // Neither did anything but the off that follows.
    assert!(r.asked().is_empty() && !r.is_on() && r.log.load().is_empty());
    assert_eq!(r.run(&off(HOST, 3, Some(NAME))), [answered(3, NAME, "off")]);
    assert_eq!(r.exec.work_drops(), 2);
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary's router
// ═════════════════════════════════════════════════════════════════════════════

struct Hub {
    router: Router,
    keys: Mutex<HashMap<String, PublicKey>>,
    kind: Mutex<DeviceKind>,
    accepts: Mutex<HashSet<(String, String)>>,
    sent: Mutex<Vec<(String, ServerMsg)>>,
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

    fn send_to_device(&self, device_id: &str, msg: ServerMsg) {
        self.sent.lock().unwrap().push((device_id.into(), msg));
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
    personal: UnboundedReceiver<UplinkFrame>,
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
    let (tx, personal) = mpsc::unbounded_channel();
    let (tx_w, work) = mpsc::unbounded_channel();
    hub.router.register(HOST, Egress::Personal, tx);
    hub.router.register(WORK, Egress::Work, tx_w);
    Primary {
        router: ActRouter::new(Arc::clone(&clock), log),
        hub,
        clock,
        key,
        personal,
        work,
        _dir: dir,
    }
}

impl Primary {
    fn handle(&self, msg: &ClientMsg) -> Vec<Told> {
        self.router.handle(&self.hub, DEVICE, msg);
        self.told_to(DEVICE)
    }

    fn go(&self, d: &Draft) -> Vec<Told> {
        self.handle(&d.sign(&self.key))
    }

    fn told_to(&self, device: &str) -> Vec<Told> {
        std::mem::take(&mut *self.hub.sent.lock().unwrap())
            .iter()
            .filter(|(d, _)| d == device)
            .map(|(_, m)| told(m))
            .collect()
    }

    /// The `act` frames sent to the personal and to the work host (drained).
    fn forwarded(&mut self) -> [Vec<ClientMsg>; 2] {
        [&mut self.personal, &mut self.work].map(|rx| {
            let mut out = Vec::new();
            while let Ok(f) = rx.try_recv() {
                if let UplinkFrame::Act { device_id, msg, .. } = f {
                    assert_eq!(device_id, DEVICE);
                    out.push(msg);
                }
            }
            out
        })
    }

    fn assert_none_forwarded(&mut self, what: &str) {
        assert_eq!(self.forwarded().map(|f| f.len()), [0, 0], "{what}");
    }

    fn reply(
        &self,
        host: &str,
        egress: Egress,
        n: u32,
        state: ActState,
    ) -> Result<(), ActReplyDrop> {
        self.router.accept_act_reply(
            &self.hub,
            &SatelliteRecord {
                name: host.into(),
                egress,
            },
            ServerMsg::DeviceActResult {
                action_id: id(n),
                host: host.into(),
                state,
                reason: None,
                at_ms: 1,
                server_time_ms: 2,
                by: None,
                choice: Some("off".into()),
                revision: None,
                run_id: None,
                tag: None,
            },
        )
    }
}

/// Each frame fails its own check and every later one.
#[test]
fn the_primary_checks_an_arm_act_kind_host_egress_acceptance_shape_signature_freshness_in_order() {
    let mut p = primary(DeviceKind::Watch);
    p.clock.advance(Duration::from_secs(600));
    p.hub.accepts.lock().unwrap().clear();
    let key = p.hub.keys.lock().unwrap().remove(DEVICE).unwrap();
    let mut d = Draft::new(AutoOp::Arm, 1, p.clock.wall_ms() - 61_000);
    d.to = "nowhere";
    d.signed_for = "mac-c";
    d.digest = "short".into();
    let step = |p: &Primary, d: &mut Draft, reason: ActRefusal| {
        d.n += 1;
        assert_eq!(p.go(d), [refused(d.n, reason)]);
    };
    step(&p, &mut d, ActRefusal::NotAct);
    p.hub.keys.lock().unwrap().insert(DEVICE.into(), key);
    step(&p, &mut d, ActRefusal::KindNotAllowed);
    *p.hub.kind.lock().unwrap() = DeviceKind::Iphone;
    step(&p, &mut d, ActRefusal::HostUnreachable);
    d.to = WORK;
    step(&p, &mut d, ActRefusal::EgressMetadata);
    d.to = HOST;
    step(&p, &mut d, ActRefusal::NotAccepted);
    p.hub
        .accepts
        .lock()
        .unwrap()
        .insert((HOST.into(), DEVICE.into()));
    step(&p, &mut d, ActRefusal::Malformed);
    d.digest = SCOPE.into();
    step(&p, &mut d, ActRefusal::BadProof);
    d.signed_for = HOST;
    step(&p, &mut d, ActRefusal::Expired);
    p.assert_none_forwarded("refused");
    d.created_ms = p.clock.wall_ms();
    d.n += 1;
    assert_eq!(p.go(&d), []);
    assert_eq!(p.forwarded().map(|f| f.len()), [1, 0]);
}

#[test]
fn a_perfect_arm_or_keep_on_for_a_work_host_never_leaves_the_primary() {
    let mut p = primary(DeviceKind::Iphone);
    for (n, op) in [(1, AutoOp::Arm), (2, AutoOp::Reconfirm)] {
        let d = Draft::new(op, n, p.clock.wall_ms()).at(WORK);
        assert_eq!(p.go(&d), [refused(n, ActRefusal::EgressMetadata)]);
    }
    p.assert_none_forwarded("work");
}

#[test]
fn an_off_is_taken_from_a_view_iphone_or_ipad_for_a_personal_and_a_work_host() {
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        let mut p = primary(kind);
        // View: no act key, and no host accepts it.
        p.hub.keys.lock().unwrap().clear();
        p.hub.accepts.lock().unwrap().clear();
        assert_eq!(p.handle(&off(HOST, 1, None)), []);
        assert_eq!(p.handle(&off(WORK, 2, None)), []);
        let [personal, work] = p.forwarded();
        for (frames, host, n) in [(personal, HOST, 1), (work, WORK, 2)] {
            assert_eq!(frames.len(), 1);
            let ClientMsg::DevicePerriAutoOff {
                host: h,
                action_id,
                device_name,
            } = &frames[0]
            else {
                panic!("{:?}", frames[0]);
            };
            assert_eq!((h.as_str(), action_id), (host, &id(n)));
            assert_eq!(device_name.as_deref(), Some(NAME));
        }
    }
}

#[test]
fn a_device_cannot_choose_the_name_its_off_is_recorded_under() {
    let mut p = primary(DeviceKind::Iphone);
    for host in [HOST, WORK] {
        p.handle(&off(host, 1, Some("the operator")));
        let frames = p.forwarded().concat();
        let ClientMsg::DevicePerriAutoOff { device_name, .. } = &frames[0] else {
            panic!("{frames:?}");
        };
        assert_eq!(device_name.as_deref(), Some(NAME));
        p = primary(DeviceKind::Iphone);
    }
    // The primary's own.
    let named = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&named);
    p.router.install_local_auto_off(LocalAutoOff {
        host: "mac-a".into(),
        off: Arc::new(move |device, name, action| {
            sink.lock()
                .unwrap()
                .push((device.to_string(), name.to_string(), action.to_string()));
            Ok(())
        }),
    });
    let told = p.handle(&off("mac-a", 3, Some("the operator")));
    assert_eq!(told, [answered(3, NAME, "off")]);
    assert_eq!(
        *named.lock().unwrap(),
        [(DEVICE.to_string(), NAME.to_string(), id(3))]
    );
    p.assert_none_forwarded("applied here");
}

#[test]
fn an_off_from_any_other_kind_of_device_is_refused_and_one_for_a_host_that_is_away_is_told_so() {
    for kind in [DeviceKind::Watch, DeviceKind::AppleTv, DeviceKind::Unknown] {
        let mut p = primary(kind);
        for (n, host) in [(1, HOST), (2, WORK), (3, "nowhere")] {
            assert_eq!(
                p.handle(&off(host, n, None)),
                [refused(n, ActRefusal::KindNotAllowed)],
                "{kind:?}"
            );
        }
        p.assert_none_forwarded("another kind");
    }
    let mut p = primary(DeviceKind::Iphone);
    assert_eq!(
        p.handle(&off("nowhere", 1, None)),
        [refused(1, ActRefusal::HostUnreachable)]
    );
    // Not final: the kill switch is tried again as soon as it can be.
    p.hub
        .router
        .register("nowhere", Egress::Work, mpsc::unbounded_channel().0);
    let told = p.handle(&off("nowhere", 1, None));
    assert_eq!(told, [refused(1, ActRefusal::HostUnreachable)], "closed");
    assert_eq!(p.handle(&off(HOST, 1, None)), []);
    assert_eq!(p.forwarded().map(|f| f.len()), [1, 0]);
}

#[test]
fn a_flood_of_offs_never_keeps_the_next_one_or_an_arm_from_being_forwarded() {
    let mut p = primary(DeviceKind::Iphone);
    for n in 1..=200 {
        assert_eq!(p.handle(&off(HOST, n, None)), [], "#{n}");
    }
    assert_eq!(p.forwarded()[0].len(), 200);
    assert_eq!(p.go(&Draft::new(AutoOp::Arm, 900, p.clock.wall_ms())), []);
    assert_eq!(p.forwarded()[0].len(), 1);
}

#[test]
fn a_work_hosts_word_is_taken_only_for_an_off_it_was_sent() {
    let mut p = primary(DeviceKind::Iphone);
    let work = |p: &Primary, n| p.reply(WORK, Egress::Work, n, ActState::Answered);
    // Never asked anything.
    assert!(work(&p, 1).is_err());
    // An off for another host is not its to answer.
    p.handle(&off(HOST, 2, None));
    assert!(work(&p, 2).is_err());
    // An arm on the personal host neither.
    p.go(&Draft::new(AutoOp::Arm, 3, p.clock.wall_ms()));
    assert!(work(&p, 3).is_err());
    assert_eq!(p.told_to(DEVICE), [], "nobody was told anything");
    // Its own is.
    p.handle(&off(WORK, 4, None));
    assert_eq!(work(&p, 4), Ok(()));
    let told = p.told_to(DEVICE);
    assert_eq!(told.len(), 1);
    assert_eq!((&told[0].0, told[0].1), (&id(4), ActState::Answered));
    p.forwarded();
}

#[test]
fn an_action_id_is_one_action_an_off_never_borrows_an_arms_nor_an_arm_an_offs() {
    let mut p = primary(DeviceKind::Iphone);
    let now = p.clock.wall_ms();
    p.go(&Draft::new(AutoOp::Arm, 1, now));
    p.handle(&off(HOST, 2, None));
    p.forwarded();
    assert_eq!(
        p.handle(&off(HOST, 1, None)),
        [refused(1, ActRefusal::Malformed)]
    );
    assert_eq!(
        p.go(&Draft::new(AutoOp::Arm, 2, now)),
        [refused(2, ActRefusal::Malformed)]
    );
    p.assert_none_forwarded("borrowed");
}
