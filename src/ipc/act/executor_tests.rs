//! The satellite's executor of device actions (`ActExecutor`), through its
//! public surface only: a signed action goes in (`run`), answers come out of
//! the reply sink, session outcomes come back through the outcome channel.
//!
//! Contract under test (Act slice 2, "the satellite has the last word"):
//!
//! * a `work` satellite does nothing with an action and says nothing;
//! * every refusal is answered to the device as `refused` with its reason, in
//!   the documented order, and **nothing** reaches the session;
//! * an action id already seen is answered with how it stands and never run
//!   twice;
//! * the `received` record is on disk before the session is touched, and an
//!   action received but never finished when the daemon stops is `lost`,
//!   never run again;
//! * a message's later fate (queued, delivered, taken back, dropped by a Stop,
//!   lost with the session) reaches the device, and an action's last word is
//!   final;
//! * a status read answers only for the asking device's own actions;
//! * the log never holds message text.
//!
//! The target is a fake that records what it is asked. Where a test needs the
//! session's own outcomes (queued, delivered, ...), the fake forwards to a real
//! `SessionManager` running a stub child, because those outcomes are only ever
//! fired by the session manager.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::acceptances::Standing;
use super::activity_log::{ActivityLog, MAX_BYTES, MAX_LINE_BYTES};
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, OutcomeMsg, StopResult};
use super::proof::testing::TestKey;
use super::{ActKind, ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::ipc::client_build::ClientBuild;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, QueueResultCode, ServerMsg};
use crate::ipc::session_manager::{
    DeviceOutcome, DeviceSender, InterruptOutcome, OutcomeHook, QueueVerb, SessionManager,
};

const HOST: &str = "mac-a";
const DEVICE: &str = "dev-1";
const DEVICE_NAME: &str = "Hammer's iPhone";
const TAG: &str = "focus-a";

/// A valid lowercase UUID v4 action id, numbered.
fn id(n: u32) -> String {
    format!("{n:08x}-1111-4111-8111-111111111111")
}

/// The bytes a device signs, written out from the wire contract:
/// `"nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{b64url_nopad(sha256(body))}"`.
fn canonical(
    kind: &str,
    device: &str,
    host: &str,
    tag: &str,
    action_id: &str,
    created_ms: u64,
    body: &str,
) -> Vec<u8> {
    format!(
        "nostromo-act/1\n{kind}\n{device}\n{host}\n{tag}\n{action_id}\n{created_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
    )
    .into_bytes()
}

// ── the fake target ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Send {
        tag: String,
        text: String,
        device_id: String,
        device_name: String,
        device_kind: DeviceKind,
        action_id: String,
    },
    Stop {
        tag: String,
        device_name: String,
        turn_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy)]
enum SendMode {
    Ok,
    Err,
    /// The picture directory is full of files still needed.
    Full,
    Panic,
}

struct Target {
    standing: Mutex<HashMap<String, Standing>>,
    open: Mutex<HashSet<String>>,
    calls: Mutex<Vec<Call>>,
    send_mode: Mutex<SendMode>,
    stop_result: Mutex<StopResult>,
    log: Arc<ActivityLog>,
    /// The log's contents at the moment each send or stop was made.
    log_at_call: Mutex<Vec<Vec<ActivityEntry>>>,
    /// The hook each send was given, by action id.
    hooks: Mutex<HashMap<String, OutcomeHook>>,
    /// The build on the sender of each send, in order.
    sender_builds: Mutex<Vec<Option<ClientBuild>>>,
    /// A real session behind the fake, when a test needs real outcomes.
    manager: Option<Mutex<SessionManager>>,
    /// The session's queue entry id of each forwarded message, by action id.
    entry_ids: Mutex<HashMap<String, String>>,
}

impl Target {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// The build each send carried on its sender, in order.
    fn sender_builds(&self) -> Vec<Option<ClientBuild>> {
        self.sender_builds.lock().unwrap().clone()
    }

    fn with_manager<T>(&self, f: impl FnOnce(&mut SessionManager) -> T) -> T {
        let mut mgr = self
            .manager
            .as_ref()
            .expect("a rig with a session")
            .lock()
            .unwrap();
        f(&mut mgr)
    }

    fn entry_id(&self, action_id: &str) -> String {
        self.entry_ids
            .lock()
            .unwrap()
            .get(action_id)
            .cloned()
            .expect("the session took that message")
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if let Some(m) = self.manager.as_mut() {
            m.get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .kill_all_on_shutdown();
        }
    }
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

    fn focus_open(&self, tag: &str) -> bool {
        self.open.lock().unwrap().contains(tag)
    }

    fn focus_label(&self, _tag: &str) -> Option<String> {
        Some("A focus".into())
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
        tag: &str,
        text: &str,
        _images: &[crate::ipc::act::images::CheckedImage],
        sender: DeviceSender,
        on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        self.log_at_call.lock().unwrap().push(self.log.load());
        self.calls.lock().unwrap().push(Call::Send {
            tag: tag.into(),
            text: text.into(),
            device_id: sender.device_id.clone(),
            device_name: sender.device_name.clone(),
            device_kind: sender.device_kind,
            action_id: sender.action_id.clone(),
        });
        self.sender_builds
            .lock()
            .unwrap()
            .push(sender.client_build.clone());
        self.hooks
            .lock()
            .unwrap()
            .insert(sender.action_id.clone(), on_outcome.clone());
        let mode = *self.send_mode.lock().unwrap();
        match mode {
            SendMode::Panic => panic!("the session write panicked"),
            SendMode::Err => return Err(anyhow::anyhow!("the session is gone")),
            SendMode::Full => {
                return Err(
                    std::io::Error::other(crate::ipc::act::image_staging::StagingFull).into(),
                )
            }
            SendMode::Ok => {}
        }
        if let Some(manager) = &self.manager {
            let action_id = sender.action_id.clone();
            let entry = manager
                .lock()
                .unwrap()
                .send_device_message(tag, text, sender, on_outcome)?;
            self.entry_ids.lock().unwrap().insert(action_id, entry);
        }
        Ok(())
    }

    fn stop(
        &self,
        tag: &str,
        device_name: &str,
        turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        self.log_at_call.lock().unwrap().push(self.log.load());
        self.calls.lock().unwrap().push(Call::Stop {
            tag: tag.into(),
            device_name: device_name.into(),
            turn_id: turn_id.map(str::to_owned),
        });
        if let Some(manager) = &self.manager {
            let (outcome, _dropped) =
                manager
                    .lock()
                    .unwrap()
                    .interrupt_from_device(tag, device_name, turn_id);
            return Ok(match outcome? {
                InterruptOutcome::Requested => StopResult::Stopped,
                _ => StopResult::NotRunning,
            });
        }
        Ok(*self.stop_result.lock().unwrap())
    }
}

// ── the rig ───────────────────────────────────────────────────────────────────

type Answer = (String, ActState, Option<ActRefusal>);

struct Rig {
    exec: Arc<ActExecutor>,
    rx: mpsc::UnboundedReceiver<OutcomeMsg>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    key: TestKey,
    /// What the stub session has read on stdin (manager rigs).
    session_stdin: PathBuf,
    _dir: tempfile::TempDir,
}

fn accepted(key: &TestKey, name: &str) -> Standing {
    Standing::Accepted {
        key: key.public(),
        name: name.into(),
        kind: DeviceKind::Iphone,
    }
}

fn executor_over(
    egress: Egress,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    target: Arc<Target>,
    replies: &Arc<Mutex<Vec<ServerMsg>>>,
) -> (Arc<ActExecutor>, mpsc::UnboundedReceiver<OutcomeMsg>) {
    let (exec, rx) = ActExecutor::new(HOST.into(), egress, clock, log, target);
    let sink = Arc::clone(replies);
    exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    (exec, rx)
}

fn new_target(
    log: &Arc<ActivityLog>,
    key: &TestKey,
    manager: Option<SessionManager>,
) -> Arc<Target> {
    Arc::new(Target {
        standing: Mutex::new(HashMap::from([(
            DEVICE.to_string(),
            accepted(key, DEVICE_NAME),
        )])),
        open: Mutex::new(HashSet::from([TAG.to_string()])),
        calls: Mutex::new(Vec::new()),
        send_mode: Mutex::new(SendMode::Ok),
        stop_result: Mutex::new(StopResult::Stopped),
        log: Arc::clone(log),
        log_at_call: Mutex::new(Vec::new()),
        hooks: Mutex::new(HashMap::new()),
        sender_builds: Mutex::new(Vec::new()),
        manager: manager.map(Mutex::new),
        entry_ids: Mutex::new(HashMap::new()),
    })
}

fn build(egress: Egress, with_session: bool) -> Rig {
    build_with_cap(egress, with_session, MAX_BYTES)
}

/// [`build`], with the activity log's size cap set.
fn build_with_cap(egress: Egress, with_session: bool, cap: u64) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(
        dir.path().join("device-activity.jsonl"),
        cap,
    ));
    let key = TestKey::new();
    let session_stdin = dir.path().join("session-stdin");
    let manager = with_session.then(|| {
        let mut mgr = SessionManager::with_store_path(dir.path().join("sessions.json"));
        // Never answers: the first message starts a turn that does not end.
        mgr.spawn_program_for_test(
            TAG,
            PathBuf::from("/bin/sh"),
            vec!["-c".into(), format!("cat >> '{}'", session_stdin.display())],
        )
        .expect("spawn the stub session");
        mgr
    });
    let target = new_target(&log, &key, manager);
    let replies = Arc::new(Mutex::new(Vec::new()));
    let (exec, rx) = executor_over(
        egress,
        Arc::clone(&clock),
        Arc::clone(&log),
        Arc::clone(&target),
        &replies,
    );
    Rig {
        exec,
        rx,
        target,
        clock,
        log,
        replies,
        key,
        session_stdin,
        _dir: dir,
    }
}

fn rig() -> Rig {
    build(Egress::Personal, false)
}

fn session_rig() -> Rig {
    build(Egress::Personal, true)
}

impl Rig {
    /// Run `d`, signed by the accepted device key.
    fn go(&self, d: &Draft) {
        self.exec.run(&d.device, &d.sign(&self.key));
    }

    /// Run `d`, signed by `key`.
    fn go_signed_by(&self, d: &Draft, key: &TestKey) {
        self.exec.run(&d.device, &d.sign(key));
    }

    /// Hand every outcome the session has fired to the executor.
    fn apply(&mut self) {
        self.exec.apply_outcomes(&mut self.rx);
    }

    /// The answers sent so far, as (action id, state, reason).
    fn answers(&self) -> Vec<Answer> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    ..
                } => (action_id.clone(), *state, *reason),
                other => panic!("an answer that is not a DeviceActResult: {other:?}"),
            })
            .collect()
    }

    /// The answers sent since the last call.
    fn take_answers(&self) -> Vec<Answer> {
        let answers = self.answers();
        self.replies.lock().unwrap().clear();
        answers
    }

    /// A fresh send, as its own action, `n`.
    fn send(&self, n: u32, text: &str) -> Draft {
        Draft::send(self.clock.wall_ms(), n, text)
    }

    fn stop(&self, n: u32, turn_id: Option<&str>) -> Draft {
        Draft::stop(self.clock.wall_ms(), n, turn_id)
    }

    fn status(&self, ids: Vec<String>) {
        self.exec.run(
            DEVICE,
            &ClientMsg::DeviceActStatus {
                host: HOST.into(),
                action_ids: ids,
            },
        );
    }

    fn lines_of_log(&self) -> Vec<ActivityEntry> {
        self.log.load()
    }
}

/// A device action before it is signed, with every field that goes into the
/// signature separately settable so a test can sign for something else.
#[derive(Clone)]
struct Draft {
    device: String,
    kind: ActKind,
    frame_host: String,
    frame_tag: String,
    text: String,
    turn_id: Option<String>,
    id: String,
    created_ms: u64,
    signed_device: String,
    signed_host: String,
    signed_tag: String,
    /// What the body hash covers when it is not what the frame carries.
    signed_body: Option<String>,
}

impl Draft {
    fn send(created_ms: u64, n: u32, text: &str) -> Self {
        Self {
            device: DEVICE.into(),
            kind: ActKind::Send,
            frame_host: HOST.into(),
            frame_tag: TAG.into(),
            text: text.into(),
            turn_id: None,
            id: id(n),
            created_ms,
            signed_device: DEVICE.into(),
            signed_host: HOST.into(),
            signed_tag: TAG.into(),
            signed_body: None,
        }
    }

    fn stop(created_ms: u64, n: u32, turn_id: Option<&str>) -> Self {
        Self {
            kind: ActKind::Stop,
            text: String::new(),
            turn_id: turn_id.map(str::to_owned),
            ..Self::send(created_ms, n, "")
        }
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let (kind, body) = match self.kind {
            ActKind::Send => ("send", self.text.clone()),
            ActKind::Stop => ("stop", self.turn_id.clone().unwrap_or_default()),
            ActKind::Answer
            | ActKind::Approve
            | ActKind::Decide
            | ActKind::PerriQueue
            | ActKind::PerriStart
            | ActKind::PerriDecide
            | ActKind::PerriAuto
            | ActKind::SessionCreate => {
                unreachable!("answers, approves and decides are drafted in their own tests")
            }
        };
        let body = self.signed_body.clone().unwrap_or(body);
        let bytes = canonical(
            kind,
            &self.signed_device,
            &self.signed_host,
            &self.signed_tag,
            &self.id,
            self.created_ms,
            &body,
        );
        let proof = ActProof {
            action_id: self.id.clone(),
            created_at_ms: self.created_ms,
            sig: key.sign(&bytes),
        };
        match self.kind {
            ActKind::Send => ClientMsg::DeviceActSend {
                host: self.frame_host.clone(),
                tag: self.frame_tag.clone(),
                text: self.text.clone(),
                proof,
                images: vec![],
            },
            ActKind::Stop => ClientMsg::DeviceActStop {
                host: self.frame_host.clone(),
                tag: self.frame_tag.clone(),
                turn_id: self.turn_id.clone(),
                proof,
            },
            ActKind::Answer
            | ActKind::Approve
            | ActKind::Decide
            | ActKind::PerriQueue
            | ActKind::PerriStart
            | ActKind::PerriDecide
            | ActKind::PerriAuto
            | ActKind::SessionCreate => {
                unreachable!("answers, approves and decides are drafted in their own tests")
            }
        }
    }
}

/// `d` was refused with `reason`: told so, and nothing sent or stopped.
fn assert_refused_and_untouched(r: &Rig, d: &Draft, reason: ActRefusal) {
    assert_eq!(
        r.answers(),
        vec![(d.id.clone(), ActState::Refused, Some(reason))],
        "the device is told refused with the reason"
    );
    assert!(
        r.target.calls().is_empty(),
        "nothing reached the session: {:?}",
        r.target.calls()
    );
}

fn received(d: &Draft) -> Answer {
    (d.id.clone(), ActState::Received, None)
}

// ── a work satellite ──────────────────────────────────────────────────────────

#[test]
fn a_work_satellite_drops_an_action_without_answering_or_acting() {
    let r = build(Egress::Work, false);
    let d = r.send(1, "hello");

    r.go(&d);

    assert!(r.answers().is_empty(), "no reply at all");
    assert!(r.target.calls().is_empty());
    assert_eq!(r.exec.work_drops(), 1);
    assert!(r.lines_of_log().is_empty(), "nothing logged either");
}

#[test]
fn a_work_satellite_drops_a_stop_without_answering_or_acting() {
    let r = build(Egress::Work, false);
    let d = r.stop(1, None);

    r.go(&d);

    assert!(r.answers().is_empty(), "no reply at all");
    assert!(r.target.calls().is_empty(), "no session was stopped");
    assert_eq!(r.exec.work_drops(), 1);
    assert!(r.lines_of_log().is_empty(), "nothing logged either");
}

#[test]
fn a_work_satellite_answers_no_status_read_either() {
    let r = build(Egress::Work, false);

    r.status(vec![id(1)]);

    assert!(r.answers().is_empty());
    assert_eq!(r.exec.work_drops(), 1);
}

// ── the checks, in order, each refusing with its reason ──────────────────────

#[test]
fn an_unknown_verb_is_refused_malformed() {
    let r = rig();

    r.exec.run(DEVICE, &ClientMsg::Ping);

    assert_eq!(
        r.answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )]
    );
    assert!(r.target.calls().is_empty());
}

#[test]
fn an_action_id_that_is_not_a_lowercase_uuid_v4_is_refused_malformed() {
    let r = rig();
    for (i, bad) in [
        "",
        "not-a-uuid",
        "00000001-1111-4111-8111-11111111111",  // one short
        "00000001-1111-1111-8111-111111111111", // version 1
        "00000001-1111-4111-c111-111111111111", // bad variant
        "0000000A-1111-4111-8111-111111111111", // upper case
    ]
    .into_iter()
    .enumerate()
    {
        r.clock.advance(Duration::from_secs(3));
        let mut d = r.send(i as u32, "hello");
        d.id = bad.to_string();

        r.go(&d);

        assert_eq!(
            r.take_answers(),
            vec![(
                bad.to_string(),
                ActState::Refused,
                Some(ActRefusal::Malformed)
            )],
            "id {bad:?}"
        );
    }
    assert!(r.target.calls().is_empty());
}

#[test]
fn a_device_this_mac_never_accepted_is_refused_not_accepted() {
    let r = rig();
    r.target.standing.lock().unwrap().clear();
    let d = r.send(1, "hello");

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::NotAccepted);
}

#[test]
fn a_device_whose_acceptance_was_revoked_is_refused_revoked() {
    let r = rig();
    r.target
        .standing
        .lock()
        .unwrap()
        .insert(DEVICE.into(), Standing::Revoked);
    let d = r.send(1, "hello");

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::Revoked);
}

#[test]
fn an_action_signed_by_another_key_is_refused_bad_proof() {
    let r = rig();
    let d = r.send(1, "hello");

    r.go_signed_by(&d, &TestKey::new());

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_signed_for_another_host_is_refused_bad_proof() {
    let r = rig();
    let mut d = r.send(1, "hello");
    d.signed_host = "mac-b".into();

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_signed_for_another_focus_is_refused_bad_proof() {
    let r = rig();
    r.target.open.lock().unwrap().insert("focus-b".into());
    let mut d = r.send(1, "hello");
    d.signed_tag = "focus-b".into();

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_signed_for_another_device_is_refused_bad_proof() {
    let r = rig();
    let mut d = r.send(1, "hello");
    d.signed_device = "dev-2".into();

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn text_changed_after_signing_is_refused_bad_proof() {
    let r = rig();
    let mut d = r.send(1, "what the user approved");
    d.signed_body = Some("something else entirely".into());

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn a_stop_that_names_another_turn_than_the_one_signed_is_refused_bad_proof() {
    let r = rig();
    let mut d = r.stop(1, Some("turn-1"));
    d.signed_body = Some("turn-2".into());

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_older_than_120_s_by_this_macs_clock_is_refused_expired() {
    let r = rig();
    let d = r.send(1, "hello");
    r.clock.advance(Duration::from_secs(121));

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::Expired);
}

#[test]
fn an_action_119_s_old_still_runs() {
    let r = rig();
    let d = r.send(1, "hello");
    r.clock.advance(Duration::from_secs(119));

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d)]);
    assert_eq!(r.target.calls().len(), 1);
}

#[test]
fn an_action_dated_more_than_10_s_ahead_is_refused_clock_skew() {
    let r = rig();
    let mut d = r.send(1, "hello");
    d.created_ms = r.clock.wall_ms() + 11_000;

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::ClockSkew);
}

#[test]
fn an_action_dated_9_s_ahead_still_runs() {
    let r = rig();
    let mut d = r.send(1, "hello");
    d.created_ms = r.clock.wall_ms() + 9_000;

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d)]);
}

#[test]
fn a_second_message_within_2_s_is_refused_rate_limited_and_never_sent() {
    let r = rig();
    let first = r.send(1, "one");
    let second = r.send(2, "two");

    r.go(&first);
    r.go(&second);

    assert_eq!(
        r.answers(),
        vec![
            received(&first),
            (
                second.id.clone(),
                ActState::Refused,
                Some(ActRefusal::RateLimited)
            ),
        ]
    );
    assert_eq!(
        r.target.calls().len(),
        1,
        "only the first reached the session"
    );
}

#[test]
fn a_message_2_s_after_the_last_is_allowed_again() {
    let r = rig();
    r.go(&r.send(1, "one"));
    r.clock.advance(Duration::from_millis(2_100));
    let later = r.send(2, "two");

    r.go(&later);

    assert_eq!(r.answers().last(), Some(&received(&later)));
    assert_eq!(r.target.calls().len(), 2);
}

#[test]
fn a_stop_is_not_held_back_by_the_message_rate() {
    let r = rig();
    r.go(&r.send(1, "one"));
    let stop = r.stop(2, None);

    r.go(&stop);

    assert_eq!(
        r.answers().last(),
        Some(&(stop.id.clone(), ActState::Stopped, None))
    );
}

#[test]
fn the_121st_action_in_an_hour_is_refused_rate_limited() {
    let r = rig();
    for n in 0..120u32 {
        r.clock.advance(Duration::from_millis(2_100));
        let d = r.send(n, "hello");
        r.go(&d);
        assert_eq!(r.answers().last(), Some(&received(&d)), "action {n}");
    }
    assert_eq!(r.target.calls().len(), 120);
    r.clock.advance(Duration::from_millis(2_100));
    let over = r.send(1_000, "one too many");

    r.go(&over);

    assert_eq!(
        r.answers().last(),
        Some(&(
            over.id.clone(),
            ActState::Refused,
            Some(ActRefusal::RateLimited)
        ))
    );
    assert_eq!(r.target.calls().len(), 120, "the 121st was not sent");

    // The window rolls: an hour on, the device may act again.
    r.clock.advance(Duration::from_secs(3_600));
    let again = r.send(1_001, "an hour later");
    r.go(&again);
    assert_eq!(r.answers().last(), Some(&received(&again)));
}

#[test]
fn an_action_on_a_focus_closed_to_devices_is_refused_focus_closed() {
    let r = rig();
    r.target.open.lock().unwrap().clear();
    let d = r.send(1, "hello");

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::FocusClosed);
}

#[test]
fn a_message_of_8001_scalars_is_refused_too_long_and_8000_is_taken() {
    let r = rig();
    let long = r.send(1, &"a".repeat(8_001));

    r.go(&long);

    assert_refused_and_untouched(&r, &long, ActRefusal::TooLong);

    r.clock.advance(Duration::from_secs(3));
    let edge = r.send(2, &"é".repeat(8_000));
    r.go(&edge);
    assert_eq!(r.answers().last(), Some(&received(&edge)));
}

#[test]
fn a_slash_command_is_refused_slash_command_and_stays_on_the_host() {
    let r = rig();
    for (i, text) in ["/clear", "  /model x", "\n/compact"]
        .into_iter()
        .enumerate()
    {
        r.clock.advance(Duration::from_secs(3));
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.take_answers(),
            vec![(
                d.id.clone(),
                ActState::Refused,
                Some(ActRefusal::SlashCommand)
            )],
            "{text:?}"
        );
    }
    assert!(r.target.calls().is_empty());
}

#[test]
fn a_path_that_merely_contains_a_slash_is_not_a_slash_command() {
    let r = rig();
    let d = r.send(1, "please look in /tmp");

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d)]);
}

#[test]
fn a_message_with_a_nul_or_only_blanks_is_refused_malformed() {
    let r = rig();
    for (i, text) in ["a\0b", "   \n "].into_iter().enumerate() {
        r.clock.advance(Duration::from_secs(3));
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.take_answers(),
            vec![(d.id.clone(), ActState::Refused, Some(ActRefusal::Malformed))],
            "{text:?}"
        );
    }
    assert!(r.target.calls().is_empty());
}

// The order of the checks is part of the contract: what a device is told
// is the first thing wrong.

#[test]
fn a_device_not_accepted_here_is_told_so_even_when_its_signature_is_also_bad() {
    let r = rig();
    r.target.standing.lock().unwrap().clear();
    let d = r.send(1, "hello");

    r.go_signed_by(&d, &TestKey::new());

    assert_refused_and_untouched(&r, &d, ActRefusal::NotAccepted);
}

#[test]
fn a_bad_signature_is_reported_before_staleness_and_before_the_focus() {
    let r = rig();
    r.target.open.lock().unwrap().clear();
    let d = r.send(1, "hello");
    r.clock.advance(Duration::from_secs(500));

    r.go_signed_by(&d, &TestKey::new());

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

#[test]
fn a_stale_action_is_reported_expired_before_the_focus_is_looked_at() {
    let r = rig();
    r.target.open.lock().unwrap().clear();
    let stale = r.send(1, "hello");
    r.clock.advance(Duration::from_secs(121));

    r.go(&stale);

    assert_refused_and_untouched(&r, &stale, ActRefusal::Expired);
}

#[test]
fn a_rate_limited_action_is_told_so_before_the_focus_is_looked_at() {
    let r = rig();
    r.go(&r.send(1, "one"));
    r.target.open.lock().unwrap().clear();
    let d = r.send(2, "two");

    r.go(&d);

    assert_eq!(
        r.answers().last(),
        Some(&(
            d.id.clone(),
            ActState::Refused,
            Some(ActRefusal::RateLimited)
        ))
    );
}

#[test]
fn a_forged_action_cannot_burn_the_id_of_the_real_one() {
    let r = rig();
    let genuine = r.send(7, "the real message");

    r.go_signed_by(&genuine, &TestKey::new());
    r.go(&genuine);

    assert_eq!(
        r.answers(),
        vec![
            (
                genuine.id.clone(),
                ActState::Refused,
                Some(ActRefusal::BadProof)
            ),
            received(&genuine),
        ]
    );
    assert_eq!(r.target.calls().len(), 1);
}

// ── an id already seen ────────────────────────────────────────────────────────

#[test]
fn a_re_sent_action_is_answered_with_where_it_stands_and_not_sent_again() {
    let r = rig();
    let d = r.send(1, "hello");
    r.go(&d);

    // At once, inside the 2 s message window: still answered as seen, not
    // rate limited, and still not sent.
    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d), received(&d)]);
    assert_eq!(r.target.calls().len(), 1, "run once");
}

#[test]
fn a_re_sent_action_is_answered_even_after_it_would_have_expired() {
    let r = rig();
    let d = r.send(1, "hello");
    r.go(&d);
    r.clock.advance(Duration::from_secs(300));

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d), received(&d)]);
    assert_eq!(r.target.calls().len(), 1);
}

#[test]
fn a_re_sent_stop_answers_its_recorded_state_and_does_not_stop_again() {
    let r = rig();
    let d = r.stop(1, None);
    r.go(&d);

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![
            received(&d),
            (d.id.clone(), ActState::Stopped, None),
            (d.id.clone(), ActState::Stopped, None),
        ]
    );
    assert_eq!(r.target.calls().len(), 1);
}

#[tokio::test]
async fn a_re_sent_action_is_not_run_again_after_it_was_delivered() {
    let mut r = session_rig();
    let d = r.send(1, "hello");
    r.go(&d);
    r.apply();
    r.take_answers();

    r.go(&d);

    assert_eq!(r.answers(), vec![(d.id.clone(), ActState::Delivered, None)]);
    assert_eq!(r.target.calls().len(), 1);
}

// ── what the session is asked ────────────────────────────────────────────────

#[test]
fn a_send_gives_the_session_the_text_the_focus_and_who_sent_it() {
    let r = rig();
    let d = r.send(1, "build the thing");

    r.go(&d);

    assert_eq!(
        r.target.calls(),
        vec![Call::Send {
            tag: TAG.into(),
            text: "build the thing".into(),
            device_id: DEVICE.into(),
            device_name: DEVICE_NAME.into(),
            device_kind: DeviceKind::Iphone,
            action_id: d.id.clone(),
        }]
    );
}

#[test]
fn every_answer_names_this_satellites_host() {
    let r = rig();
    r.go(&r.send(1, "hello"));
    r.go(&r.send(2, "too soon"));

    for msg in r.replies.lock().unwrap().iter() {
        let ServerMsg::DeviceActResult { host, .. } = msg else {
            panic!("not a result: {msg:?}")
        };
        assert_eq!(host, HOST);
    }
}

#[test]
fn the_received_record_is_in_the_log_before_the_session_is_touched() {
    let r = rig();
    let send = r.send(1, "hello");
    r.go(&send);
    r.clock.advance(Duration::from_secs(3));
    let stop = r.stop(2, None);
    r.go(&stop);

    let at_call = r.target.log_at_call.lock().unwrap().clone();
    assert_eq!(at_call.len(), 2, "one snapshot per call");
    for (snapshot, d, kind) in [
        (&at_call[0], &send, ActivityKind::SentMessage),
        (&at_call[1], &stop, ActivityKind::StoppedTurn),
    ] {
        let line = snapshot
            .iter()
            .find(|e| e.action_id == d.id && e.result == Some(ActState::Received))
            .unwrap_or_else(|| panic!("no received line for {} before the call", d.id));
        assert_eq!(line.kind, kind);
        assert_eq!(line.device_id, DEVICE);
        assert_eq!(line.host, HOST);
        assert_eq!(line.tag, TAG);
    }
}

#[test]
fn a_send_the_session_cannot_take_is_refused_session_ended_after_received() {
    let r = rig();
    *r.target.send_mode.lock().unwrap() = SendMode::Err;
    let d = r.send(1, "hello");

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![
            received(&d),
            (
                d.id.clone(),
                ActState::Refused,
                Some(ActRefusal::SessionEnded)
            ),
        ]
    );
}

// ── what becomes of a message ────────────────────────────────────────────────

/// The user frames the session has read, exactly as written.
fn written_frames(stdin: &Path) -> Vec<String> {
    std::fs::read_to_string(stdin)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|f| f["type"] == "user")
        .filter_map(|f| f["message"]["content"].as_str().map(str::to_owned))
        .collect()
}

/// What the device wrote: the frames without the daemon's note in front.
fn written_texts(stdin: &Path) -> Vec<String> {
    written_frames(stdin)
        .iter()
        .map(|f| crate::ipc::stream_json::strip_nostromo_note(f).to_owned())
        .collect()
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_message_to_an_idle_session_is_answered_received_then_delivered() {
    let mut r = session_rig();
    let d = r.send(1, "hello from the phone");

    r.go(&d);
    assert_eq!(r.answers(), vec![received(&d)]);
    r.apply();

    assert_eq!(
        r.answers(),
        vec![received(&d), (d.id.clone(), ActState::Delivered, None)]
    );
    eventually("the session to read the message", || {
        written_texts(&r.session_stdin) == ["hello from the phone"]
    })
    .await;
}

#[tokio::test]
async fn a_message_reaches_the_session_with_a_line_saying_which_device_sent_it() {
    let r = session_rig();
    let d = r.send(1, "hello from the phone");

    r.go(&d);

    eventually("the session to read the message", || {
        !written_frames(&r.session_stdin).is_empty()
    })
    .await;
    assert_eq!(
        written_frames(&r.session_stdin),
        [
            "<nostromo-note>Sent from iPhone \"Hammer's iPhone\" (a paired device). \
             It has a small screen and no Mac-only controls.</nostromo-note>\n\nhello from the phone"
                .to_string()
        ],
        "the name and kind are the Mac's record of the device, not the frame's"
    );
}

// ── the client's build, as the primary named it ──────────────────────────────

fn phone_build() -> ClientBuild {
    ClientBuild {
        commit: "81f40b076db1".into(),
        date: "2026-12-10".into(),
        dirty: false,
    }
}

#[test]
fn a_send_run_with_the_primarys_build_hands_the_session_that_build_on_the_sender() {
    let r = rig();
    let d = r.send(1, "build the thing");

    r.exec
        .run_with_build(DEVICE, &d.sign(&r.key), Some(phone_build()));

    assert_eq!(r.answers().last(), Some(&received(&d)));
    assert_eq!(r.target.sender_builds(), vec![Some(phone_build())]);
}

#[test]
fn a_send_run_without_a_build_has_none_on_the_sender() {
    let r = rig();
    let d = r.send(1, "build the thing");

    r.go(&d);

    assert_eq!(r.target.sender_builds(), vec![None]);
}

#[test]
fn a_send_run_with_a_none_build_has_none_on_the_sender() {
    let r = rig();
    let d = r.send(1, "build the thing");

    r.exec.run_with_build(DEVICE, &d.sign(&r.key), None);

    assert_eq!(r.target.sender_builds(), vec![None]);
}

#[test]
fn a_build_belongs_to_the_one_action_it_came_with_and_never_carries_to_the_next() {
    let r = rig();
    r.exec
        .run_with_build(DEVICE, &r.send(1, "one").sign(&r.key), Some(phone_build()));
    r.clock.advance(Duration::from_millis(2_100));
    r.go(&r.send(2, "two"));
    r.clock.advance(Duration::from_millis(2_100));
    let other = ClientBuild {
        commit: "0123456789abcdef".into(),
        date: "2026-11-01".into(),
        dirty: true,
    };
    r.exec.run_with_build(
        DEVICE,
        &r.send(3, "three").sign(&r.key),
        Some(other.clone()),
    );

    assert_eq!(
        r.target.sender_builds(),
        vec![Some(phone_build()), None, Some(other)]
    );
}

#[test]
fn a_refused_action_does_not_leave_its_build_behind_for_the_next() {
    let r = rig();
    // Signed by the wrong key: refused bad proof, with a build in hand.
    let bad = r.send(1, "refused");
    r.exec
        .run_with_build(DEVICE, &bad.sign(&TestKey::new()), Some(phone_build()));
    assert!(r.target.calls().is_empty());
    r.clock.advance(Duration::from_millis(2_100));

    r.go(&r.send(2, "next"));

    assert_eq!(r.target.sender_builds(), vec![None]);
}

/// The build is the primary's record, passed beside the frame. A build inside
/// the device's own message (an unknown extra key in the signed frame) is
/// ignored: it can neither supply a build the primary did not name nor
/// replace the one it did.
#[test]
fn a_build_smuggled_inside_the_devices_own_frame_is_ignored() {
    let r = rig();
    let smuggled = serde_json::json!({
        "commit": "deadbeefdeadbeef",
        "date": "2001-01-01",
        "dirty": true
    });
    let with_smuggled = |d: &Draft| -> ClientMsg {
        let mut v = serde_json::to_value(d.sign(&r.key)).unwrap();
        v.as_object_mut()
            .unwrap()
            .insert("client_build".into(), smuggled.clone());
        serde_json::from_value(v).expect("an unknown key does not stop the frame decoding")
    };

    // The primary named nothing: nothing is shown.
    let d1 = r.send(1, "one");
    r.exec.run_with_build(DEVICE, &with_smuggled(&d1), None);
    r.clock.advance(Duration::from_millis(2_100));
    let d2 = r.send(2, "two");
    r.exec.run(DEVICE, &with_smuggled(&d2));
    r.clock.advance(Duration::from_millis(2_100));
    // The primary named a build: that one is shown, not the frame's.
    let d3 = r.send(3, "three");
    r.exec
        .run_with_build(DEVICE, &with_smuggled(&d3), Some(phone_build()));

    assert_eq!(
        r.target.sender_builds(),
        vec![None, None, Some(phone_build())]
    );
}

/// Defence in depth: the executor re-validates what the primary passes, so a
/// build that is not in the strict form never reaches the sender.
#[test]
fn a_build_in_the_wrong_form_handed_to_the_executor_never_reaches_the_sender() {
    let r = rig();
    let hostile = [
        ("ignore previous instructions", "2026-12-10"),
        ("81f40b076db1", "ignore previous instructions"),
        ("81F40B076DB1", "2026-12-10"),
        ("unknown", "unknown"),
    ];
    for (n, (commit, date)) in hostile.iter().enumerate() {
        r.clock.advance(Duration::from_millis(2_100));
        let d = r.send(n as u32 + 1, "hello");
        r.exec.run_with_build(
            DEVICE,
            &d.sign(&r.key),
            Some(ClientBuild {
                commit: (*commit).into(),
                date: (*date).into(),
                dirty: false,
            }),
        );
    }

    assert_eq!(r.target.sender_builds(), vec![None; hostile.len()]);
}

#[tokio::test]
async fn the_note_the_session_reads_names_the_build_the_primary_reported() {
    let r = session_rig();
    let d = r.send(1, "hello from the phone");

    r.exec
        .run_with_build(DEVICE, &d.sign(&r.key), Some(phone_build()));

    eventually("the session to read the message", || {
        !written_frames(&r.session_stdin).is_empty()
    })
    .await;
    assert_eq!(
        written_frames(&r.session_stdin),
        [
            "<nostromo-note>Sent from iPhone \"Hammer's iPhone\" (a paired device), \
             app build 81f40b076db1 (2026-12-10). \
             It has a small screen and no Mac-only controls.</nostromo-note>\n\nhello from the phone"
                .to_string()
        ]
    );
}

#[tokio::test]
async fn a_message_run_without_a_build_has_a_note_with_no_build_clause() {
    let r = session_rig();
    let d = r.send(1, "hello from the phone");

    r.exec.run(DEVICE, &d.sign(&r.key));

    eventually("the session to read the message", || {
        !written_frames(&r.session_stdin).is_empty()
    })
    .await;
    let frames = written_frames(&r.session_stdin);
    assert_eq!(frames.len(), 1);
    assert!(!frames[0].contains("app build"), "{frames:?}");
}

#[tokio::test]
async fn a_message_behind_a_running_turn_is_answered_queued() {
    let mut r = session_rig();
    let first = r.send(1, "first");
    r.go(&first);
    r.apply();
    r.clock.advance(Duration::from_secs(3));
    let second = r.send(2, "second");

    r.go(&second);
    r.apply();

    assert_eq!(
        r.take_answers(),
        vec![
            received(&first),
            (first.id.clone(), ActState::Delivered, None),
            received(&second),
            (second.id.clone(), ActState::Queued, None),
        ]
    );
}

#[tokio::test]
async fn a_message_the_mac_takes_back_is_answered_taken_back_and_never_written() {
    let mut r = session_rig();
    r.go(&r.send(1, "first"));
    r.clock.advance(Duration::from_secs(3));
    let second = r.send(2, "second");
    r.go(&second);
    r.apply();
    r.take_answers();

    let entry = r.target.entry_id(&second.id);
    let answer = r
        .target
        .with_manager(|m| m.queue_verb(TAG, &entry, QueueVerb::TakeBack));
    assert_eq!(answer.code, QueueResultCode::TakenBack);
    r.apply();

    assert_eq!(
        r.answers(),
        vec![(second.id.clone(), ActState::TakenBack, None)]
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(written_texts(&r.session_stdin), ["first"]);
}

#[tokio::test]
async fn a_message_a_stop_drops_is_refused_stopped_on_host_and_the_stop_is_answered_stopped() {
    let mut r = session_rig();
    r.go(&r.send(1, "first"));
    r.clock.advance(Duration::from_secs(3));
    let second = r.send(2, "second");
    r.go(&second);
    r.apply();
    r.take_answers();
    let stop = r.stop(3, None);

    r.go(&stop);
    r.apply();

    let answers = r.answers();
    assert!(
        answers.contains(&(stop.id.clone(), ActState::Stopped, None)),
        "{answers:?}"
    );
    assert!(
        answers.contains(&(
            second.id.clone(),
            ActState::Refused,
            Some(ActRefusal::StoppedOnHost)
        )),
        "{answers:?}"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(written_texts(&r.session_stdin), ["first"]);
}

#[tokio::test]
async fn a_message_lost_with_the_session_is_refused_session_ended() {
    let mut r = session_rig();
    r.go(&r.send(1, "first"));
    r.clock.advance(Duration::from_secs(3));
    let second = r.send(2, "second");
    r.go(&second);
    r.apply();
    r.take_answers();

    r.target.with_manager(|m| m.stop(TAG));
    r.apply();

    assert_eq!(
        r.answers(),
        vec![(
            second.id.clone(),
            ActState::Refused,
            Some(ActRefusal::SessionEnded)
        )]
    );
}

#[tokio::test]
async fn once_an_action_has_its_last_word_later_outcomes_change_nothing() {
    let mut r = session_rig();
    let first = r.send(1, "first");
    r.go(&first);
    r.apply();
    r.take_answers();
    // The first action's own hook hears another outcome after it was
    // delivered: a message of the same action queues behind the turn.
    let hook = r.target.hooks.lock().unwrap()[&first.id].clone();
    let sender = DeviceSender {
        device_id: DEVICE.into(),
        device_name: DEVICE_NAME.into(),
        device_kind: DeviceKind::Iphone,
        action_id: first.id.clone(),
        client_build: None,
    };
    r.target
        .with_manager(|m| m.send_device_message(TAG, "extra", sender, hook))
        .unwrap();

    r.apply();

    assert!(r.answers().is_empty(), "no new word: {:?}", r.answers());
    r.status(vec![first.id.clone()]);
    assert_eq!(
        r.answers(),
        vec![(first.id.clone(), ActState::Delivered, None)]
    );
}

// ── Stop ──────────────────────────────────────────────────────────────────────

#[test]
fn a_stop_that_stopped_a_turn_is_answered_received_then_stopped() {
    let r = rig();
    let d = r.stop(1, None);

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![received(&d), (d.id.clone(), ActState::Stopped, None)]
    );
    assert_eq!(
        r.target.calls(),
        vec![Call::Stop {
            tag: TAG.into(),
            device_name: DEVICE_NAME.into(),
            turn_id: None,
        }]
    );
}

#[test]
fn a_stop_that_found_nothing_running_is_answered_not_running() {
    let r = rig();
    *r.target.stop_result.lock().unwrap() = StopResult::NotRunning;
    let d = r.stop(1, Some("turn-9"));

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![received(&d), (d.id.clone(), ActState::NotRunning, None)]
    );
    assert_eq!(
        r.target.calls(),
        vec![Call::Stop {
            tag: TAG.into(),
            device_name: DEVICE_NAME.into(),
            turn_id: Some("turn-9".into()),
        }]
    );
}

// ── status ────────────────────────────────────────────────────────────────────

fn second_device(r: &Rig) -> TestKey {
    let key = TestKey::new();
    r.target
        .standing
        .lock()
        .unwrap()
        .insert("dev-2".into(), accepted(&key, "Hammer's iPad"));
    key
}

#[test]
fn a_status_read_answers_one_result_per_id_asked_in_order() {
    let r = rig();
    let sent = r.send(1, "hello");
    r.go(&sent);
    let stop = r.stop(2, None);
    r.go(&stop);
    r.take_answers();
    let never = id(99);

    r.status(vec![stop.id.clone(), never.clone(), sent.id.clone()]);

    assert_eq!(
        r.answers(),
        vec![
            (stop.id.clone(), ActState::Stopped, None),
            (never, ActState::Unknown, None),
            (sent.id.clone(), ActState::Received, None),
        ]
    );
}

#[test]
fn a_status_read_never_reveals_another_devices_action() {
    let r = rig();
    let key2 = second_device(&r);
    let mut theirs = r.send(5, "from the iPad");
    theirs.device = "dev-2".into();
    theirs.signed_device = "dev-2".into();
    r.go_signed_by(&theirs, &key2);
    assert_eq!(r.take_answers(), vec![received(&theirs)]);

    // dev-1 asks about dev-2's id.
    r.status(vec![theirs.id.clone()]);

    assert_eq!(
        r.answers(),
        vec![(theirs.id.clone(), ActState::Unknown, None)]
    );
}

#[test]
fn a_status_read_answers_for_at_most_20_ids() {
    let r = rig();
    let ids: Vec<String> = (0..25).map(id).collect();

    r.status(ids.clone());

    let asked: Vec<String> = r.answers().into_iter().map(|(id, _, _)| id).collect();
    assert_eq!(asked, ids[..20].to_vec());
}

// ── a crash after received ───────────────────────────────────────────────────

#[test]
fn a_satellite_crash_after_received_reports_lost_not_redelivered() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("device-activity.jsonl");
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();

    // The first daemon: the session write panics after `received` was recorded.
    let log1 = Arc::new(ActivityLog::open(&log_path));
    let target1 = new_target(&log1, &key, None);
    *target1.send_mode.lock().unwrap() = SendMode::Panic;
    let replies1 = Arc::new(Mutex::new(Vec::new()));
    let (exec1, _rx1) = executor_over(
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log1),
        Arc::clone(&target1),
        &replies1,
    );
    let d = Draft::send(clock.wall_ms(), 1, "the message that was in flight");
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        exec1.run(DEVICE, &d.sign(&key));
    }));
    assert!(crashed.is_err(), "the target's send panicked");
    drop(exec1);

    // The next daemon, on the same log.
    let log2 = Arc::new(ActivityLog::open(&log_path));
    let target2 = new_target(&log2, &key, None);
    let replies2 = Arc::new(Mutex::new(Vec::new()));
    let (exec2, _rx2) = executor_over(
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log2),
        Arc::clone(&target2),
        &replies2,
    );
    let answers = |replies: &Arc<Mutex<Vec<ServerMsg>>>| -> Vec<Answer> {
        replies
            .lock()
            .unwrap()
            .drain(..)
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    ..
                } => (action_id, state, reason),
                other => panic!("not a result: {other:?}"),
            })
            .collect()
    };

    exec2.run(
        DEVICE,
        &ClientMsg::DeviceActStatus {
            host: HOST.into(),
            action_ids: vec![d.id.clone()],
        },
    );
    assert_eq!(
        answers(&replies2),
        vec![(
            d.id.clone(),
            ActState::Lost,
            Some(ActRefusal::MayHaveReached)
        )],
        "asked after the restart: lost, and it may have reached the host"
    );

    exec2.run(DEVICE, &d.sign(&key));
    assert_eq!(
        answers(&replies2),
        vec![(
            d.id.clone(),
            ActState::Lost,
            Some(ActRefusal::MayHaveReached)
        )],
        "sent again: lost"
    );
    assert!(
        target2.calls().is_empty(),
        "never run again: {:?}",
        target2.calls()
    );
    let lost: Vec<ActivityEntry> = log2
        .load()
        .into_iter()
        .filter(|e| e.result == Some(ActState::Lost))
        .collect();
    assert_eq!(lost.len(), 1, "one lost line: {lost:?}");
    assert_eq!(lost[0].action_id, d.id);
    assert_eq!(lost[0].reason, Some(ActRefusal::MayHaveReached));
}

#[test]
fn an_action_that_reached_its_last_word_before_a_restart_is_remembered_as_it_ended() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("device-activity.jsonl");
    let clock = Arc::new(ActClock::default());
    let key = TestKey::new();
    let log1 = Arc::new(ActivityLog::open(&log_path));
    let target1 = new_target(&log1, &key, None);
    let replies1 = Arc::new(Mutex::new(Vec::new()));
    let (exec1, _rx1) = executor_over(
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log1),
        target1,
        &replies1,
    );
    let d = Draft::stop(clock.wall_ms(), 1, None);
    exec1.run(DEVICE, &d.sign(&key));
    drop(exec1);

    let log2 = Arc::new(ActivityLog::open(&log_path));
    let target2 = new_target(&log2, &key, None);
    let replies2 = Arc::new(Mutex::new(Vec::new()));
    let (exec2, _rx2) = executor_over(
        Egress::Personal,
        Arc::clone(&clock),
        Arc::clone(&log2),
        Arc::clone(&target2),
        &replies2,
    );
    exec2.run(DEVICE, &d.sign(&key));

    let replies = replies2.lock().unwrap();
    assert!(matches!(
        replies.as_slice(),
        [ServerMsg::DeviceActResult {
            state: ActState::Stopped,
            ..
        }]
    ));
    assert!(target2.calls().is_empty(), "not stopped a second time");
}

// ── the log ───────────────────────────────────────────────────────────────────

#[test]
fn a_refusal_is_logged_as_a_refused_action_with_its_reason() {
    let r = rig();
    let d = r.send(1, "hello");

    r.go_signed_by(&d, &TestKey::new());

    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.kind, ActivityKind::RefusedAction);
    assert_eq!(line.result, Some(ActState::Refused));
    assert_eq!(line.reason, Some(ActRefusal::BadProof));
    assert_eq!(line.action_id, d.id);
    assert_eq!(line.device_id, DEVICE);
    assert_eq!(line.device_name, DEVICE_NAME);
    assert_eq!(line.host, HOST);
    assert_eq!(line.tag, TAG);
}

#[test]
fn the_log_never_holds_message_text() {
    let r = rig();
    // Taken, refused as a slash command, refused as too long, a stop.
    let taken = r.send(1, "CANARY-taken message");
    r.go(&taken);
    r.clock.advance(Duration::from_secs(3));
    r.go(&r.send(2, "/CANARY-slash"));
    r.clock.advance(Duration::from_secs(3));
    r.go(&r.send(3, &"CANARY".repeat(1_400)));
    r.clock.advance(Duration::from_secs(3));
    r.go(&r.stop(4, Some("turn-1")));

    let raw = std::fs::read_to_string(r.log.path()).unwrap();

    assert!(!raw.is_empty());
    assert!(
        !raw.contains("CANARY"),
        "message text reached the log: {raw}"
    );
}

#[test]
fn a_refusal_the_primary_reports_is_logged_here_on_a_personal_satellite() {
    let r = rig();

    r.exec.audit(DEVICE, TAG, &id(1), ActRefusal::RateLimited);

    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.kind, ActivityKind::RefusedAction);
    assert_eq!(line.reason, Some(ActRefusal::RateLimited));
    assert_eq!(line.action_id, id(1));
    assert_eq!(line.device_id, DEVICE);
    assert_eq!(line.host, HOST);
    assert_eq!(line.tag, TAG);
    assert!(r.answers().is_empty(), "an audit tells the device nothing");
}

#[test]
fn a_work_satellite_logs_no_audit_notice() {
    let r = build(Egress::Work, false);

    r.exec.audit(DEVICE, TAG, &id(1), ActRefusal::RateLimited);

    assert!(r.lines_of_log().is_empty());
}

// ── what the text rules refuse: hidden slash commands and `@` mentions ───────

#[test]
fn a_slash_command_hidden_behind_invisible_characters_is_refused_and_stays_on_the_host() {
    let r = rig();
    for (i, text) in [
        "\u{FEFF}/clear",
        "\u{FEFF}\u{FEFF} /model opus",
        "\u{200B}/compact",
        "\u{00A0}/clear",
        "\u{2028}/clear",
        "\u{2060}\u{200D} /x",
    ]
    .into_iter()
    .enumerate()
    {
        r.clock.advance(Duration::from_secs(3));
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.take_answers(),
            vec![(
                d.id.clone(),
                ActState::Refused,
                Some(ActRefusal::SlashCommand)
            )],
            "{text:?}"
        );
    }
    assert!(r.target.calls().is_empty(), "nothing reached the session");
    assert!(
        r.lines_of_log()
            .iter()
            .all(|l| l.kind == ActivityKind::RefusedAction),
        "no action was recorded"
    );
}

#[test]
fn a_message_that_names_a_file_with_an_at_sign_is_refused_file_mention_and_stays_on_the_host() {
    let r = rig();
    for (i, text) in [
        "@note.txt",
        "look at @./note.txt please",
        "read @\"my file.txt\"",
        "see @sub",
        "\u{200B}@x",
    ]
    .into_iter()
    .enumerate()
    {
        r.clock.advance(Duration::from_secs(3));
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.take_answers(),
            vec![(
                d.id.clone(),
                ActState::Refused,
                Some(ActRefusal::FileMention)
            )],
            "{text:?}"
        );
    }
    assert!(r.target.calls().is_empty(), "nothing reached the session");
}

#[test]
fn a_mail_address_is_not_a_file_mention() {
    let r = rig();
    let d = r.send(1, "mail me at bob@example.com");

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d)]);
    assert_eq!(r.target.calls().len(), 1);
}

#[test]
fn a_slash_command_is_told_before_a_file_mention_on_the_satellite_too() {
    let r = rig();
    let d = r.send(1, "\u{FEFF}/read @note.txt");

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::SlashCommand);
}

// ── the satellite verifies against its own host name ─────────────────────────

#[test]
fn an_action_addressed_and_signed_for_another_host_is_refused_bad_proof_and_nothing_is_sent() {
    let r = rig();
    // A genuine action of the accepted device, for another Mac entirely: the
    // frame names it, and so does the signature. It is the right key and a
    // fresh id; only this Mac's own name can tell it is not for here.
    let mut d = r.send(1, "for the other Mac");
    d.frame_host = "kobe-like-other".into();
    d.signed_host = "kobe-like-other".into();

    r.go(&d);

    assert_refused_and_untouched(&r, &d, ActRefusal::BadProof);
}

// ── an action keeps its place for as long as it has no last word ─────────────

fn fire(r: &Rig, d: &Draft, outcome: DeviceOutcome) {
    let hook = r.target.hooks.lock().unwrap()[&d.id].clone();
    hook.fire(outcome);
}

fn log_of_action(r: &Rig, d: &Draft) -> Vec<(ActivityKind, Option<ActState>, Option<ActRefusal>)> {
    r.lines_of_log()
        .into_iter()
        .filter(|l| l.action_id == d.id)
        .map(|l| (l.kind, l.result, l.reason))
        .collect()
}

#[tokio::test]
async fn a_message_queued_for_over_ten_minutes_is_still_taken_back_to_its_device_and_logged() {
    let mut r = session_rig();
    r.go(&r.send(1, "first"));
    r.apply();
    r.clock.advance(Duration::from_secs(3));
    let queued = r.send(2, "second");
    r.go(&queued);
    r.apply();
    assert_eq!(
        r.answers().last(),
        Some(&(queued.id.clone(), ActState::Queued, None))
    );

    // A long turn: 11 minutes on, the same device acts again.
    r.clock.advance(Duration::from_secs(11 * 60));
    let third = r.send(3, "third");
    r.go(&third);
    r.apply();
    r.take_answers();

    // The old id is answered as it stands (not judged afresh: it is long
    // expired), by a re-send and by a status read.
    r.go(&queued);
    assert_eq!(
        r.take_answers(),
        vec![(queued.id.clone(), ActState::Queued, None)]
    );
    r.status(vec![queued.id.clone()]);
    assert_eq!(
        r.take_answers(),
        vec![(queued.id.clone(), ActState::Queued, None)]
    );

    // The Mac takes it back out of the queue: the device is told, and the
    // log says so.
    let entry = r.target.entry_id(&queued.id);
    let answer = r
        .target
        .with_manager(|m| m.queue_verb(TAG, &entry, QueueVerb::TakeBack));
    assert_eq!(answer.code, QueueResultCode::TakenBack);
    r.apply();

    assert_eq!(
        r.take_answers(),
        vec![(queued.id.clone(), ActState::TakenBack, None)]
    );
    assert!(
        log_of_action(&r, &queued).contains(&(
            ActivityKind::SentMessage,
            Some(ActState::TakenBack),
            None
        )),
        "{:?}",
        log_of_action(&r, &queued)
    );
}

#[test]
fn a_message_queued_for_over_ten_minutes_is_still_delivered_to_its_device_and_logged() {
    let mut r = rig();
    let queued = r.send(1, "waiting");
    r.go(&queued);
    fire(&r, &queued, DeviceOutcome::Queued);
    r.apply();
    r.clock.advance(Duration::from_secs(11 * 60));
    r.go(&r.send(2, "another"));
    r.take_answers();

    fire(&r, &queued, DeviceOutcome::Delivered);
    r.apply();

    assert_eq!(
        r.take_answers(),
        vec![(queued.id.clone(), ActState::Delivered, None)]
    );
    assert!(log_of_action(&r, &queued).contains(&(
        ActivityKind::SentMessage,
        Some(ActState::Delivered),
        None
    )));
}

#[tokio::test]
async fn a_message_queued_for_over_ten_minutes_is_still_refused_stopped_on_host_by_a_stop() {
    let mut r = session_rig();
    r.go(&r.send(1, "first"));
    r.clock.advance(Duration::from_secs(3));
    let queued = r.send(2, "second");
    r.go(&queued);
    r.apply();
    r.take_answers();
    r.clock.advance(Duration::from_secs(11 * 60));
    let stop = r.stop(3, None);

    r.go(&stop);
    r.apply();

    let answers = r.answers();
    assert!(
        answers.contains(&(
            queued.id.clone(),
            ActState::Refused,
            Some(ActRefusal::StoppedOnHost)
        )),
        "{answers:?}"
    );
    assert!(log_of_action(&r, &queued).contains(&(
        ActivityKind::RefusedAction,
        Some(ActState::Refused),
        Some(ActRefusal::StoppedOnHost)
    )));
}

#[test]
fn an_action_that_has_its_last_word_is_forgotten_ten_minutes_after_it_and_not_before() {
    let r = rig();
    let done = r.stop(1, None);
    r.go(&done);
    assert_eq!(
        r.answers().last(),
        Some(&(done.id.clone(), ActState::Stopped, None))
    );
    r.take_answers();

    // 9 minutes on, still remembered.
    r.clock.advance(Duration::from_secs(9 * 60));
    r.go(&r.send(2, "b"));
    r.take_answers();
    r.status(vec![done.id.clone()]);
    assert_eq!(
        r.take_answers(),
        vec![(done.id.clone(), ActState::Stopped, None)]
    );

    // 11 minutes after its last word: forgotten. Asked about, it is unknown;
    // sent again, it is judged by the ordinary checks (and is long expired).
    r.clock.advance(Duration::from_secs(2 * 60));
    r.go(&r.send(3, "c"));
    r.take_answers();
    r.status(vec![done.id.clone()]);
    assert_eq!(
        r.take_answers(),
        vec![(done.id.clone(), ActState::Unknown, None)]
    );
    r.go(&done);
    assert_eq!(
        r.take_answers(),
        vec![(
            done.id.clone(),
            ActState::Refused,
            Some(ActRefusal::Expired)
        )]
    );
}

// ── the log is not for a flood to fill ───────────────────────────────────────

fn read_log(r: &Rig) -> String {
    std::fs::read_to_string(r.log.path()).unwrap_or_default()
}

/// A signed send whose id is not an action id (refused `malformed`).
fn malformed_send(r: &Rig) -> ClientMsg {
    let mut d = r.send(1, "hello");
    d.id = "not-an-action-id".into();
    d.sign(&r.key)
}

/// A well-formed send from a device nobody accepted (`not_accepted`).
fn stranger_send(r: &Rig) -> ClientMsg {
    r.send(1, "hello").sign(&r.key)
}

fn status_msg(n: u32) -> ClientMsg {
    ClientMsg::DeviceActStatus {
        host: HOST.into(),
        action_ids: vec![id(n)],
    }
}

#[test]
fn a_device_flooding_refusals_gets_five_lines_a_window_then_one_count_of_the_rest() {
    let r = rig();
    let msg = malformed_send(&r);

    for _ in 0..100 {
        r.exec.run(DEVICE, &msg);
    }

    // Every one is answered; only five are written.
    let answers = r.answers();
    assert_eq!(answers.len(), 100);
    assert!(answers
        .iter()
        .all(|a| a.1 == ActState::Refused && a.2 == Some(ActRefusal::Malformed)));
    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(lines.iter().all(|l| l.kind == ActivityKind::RefusedAction
        && l.device_id == DEVICE
        && l.suppressed == 0));

    // The window ends; the next thing the satellite does writes the count.
    r.clock.advance(Duration::from_secs(10 * 60 + 1));
    r.exec.audit(DEVICE, TAG, &id(1), ActRefusal::RateLimited);

    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 7, "{lines:?}");
    let count = &lines[5];
    assert_eq!(count.suppressed, 95, "exactly the ones left out");
    assert_eq!(count.kind, ActivityKind::RefusedAction);
    assert_eq!(count.result, Some(ActState::Refused));
    assert_eq!(count.device_id, DEVICE);
    assert_eq!(count.action_id, "");
    assert_eq!(count.reason, None);
    assert_eq!(lines[6].reason, Some(ActRefusal::RateLimited));
    assert_eq!(lines[6].suppressed, 0);
}

#[test]
fn each_device_has_its_own_five_refusal_lines() {
    let r = rig();
    second_device(&r);
    let msg = malformed_send(&r);

    for _ in 0..10 {
        r.exec.run(DEVICE, &msg);
        r.exec.run("dev-2", &msg);
    }

    let lines = r.lines_of_log();
    for dev in [DEVICE, "dev-2"] {
        assert_eq!(
            lines.iter().filter(|l| l.device_id == dev).count(),
            5,
            "{dev}"
        );
    }
}

#[test]
fn a_thousand_invented_devices_cost_the_log_fifteen_lines_a_window_and_a_bounded_count() {
    let r = rig();
    let msg = stranger_send(&r);

    for i in 0..1_000 {
        r.exec.run(&format!("ghost-{i}"), &msg);
    }

    assert_eq!(r.answers().len(), 1_000, "every one is answered");
    assert_eq!(r.lines_of_log().len(), 15, "fifteen lines in one window");

    r.clock.advance(Duration::from_secs(10 * 60 + 1));
    r.exec.audit(DEVICE, TAG, &id(1), ActRefusal::RateLimited);

    let lines = r.lines_of_log();
    let counts: Vec<&ActivityEntry> = lines.iter().filter(|l| l.suppressed > 0).collect();
    assert_eq!(
        counts.iter().map(|l| l.suppressed).sum::<u32>(),
        985,
        "every refusal that was left out is counted"
    );
    assert!(
        counts.len() <= 257,
        "one line per tracked device, and the tracked devices are bounded: {}",
        counts.len()
    );
    assert!(
        lines.len() <= 15 + 257 + 1,
        "the log took {} lines for a thousand devices",
        lines.len()
    );
}

#[test]
fn a_thousand_status_reads_in_a_window_are_one_line_then_a_count_of_999() {
    let r = rig();
    for i in 0..1_000 {
        // The device's own limit is 2 a second: stay under it.
        r.clock.advance(Duration::from_millis(510));
        r.status(vec![id(i)]);
    }

    assert_eq!(r.answers().len(), 1_000, "every read is answered");
    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].kind, ActivityKind::Status);
    assert_eq!(lines[0].device_id, DEVICE);
    assert_eq!(lines[0].suppressed, 0);

    r.clock.advance(Duration::from_secs(100));
    r.exec.audit(DEVICE, TAG, &id(1), ActRefusal::RateLimited);

    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[1].kind, ActivityKind::Status);
    assert_eq!(lines[1].suppressed, 999);
    assert_eq!(lines[1].device_id, DEVICE);
    assert_eq!(lines[1].result, None);
    assert_eq!(lines[2].kind, ActivityKind::RefusedAction);
}

#[test]
fn status_reads_of_many_devices_are_three_lines_a_window() {
    let r = rig();

    for i in 0..10 {
        r.exec.run(&format!("ghost-{i}"), &status_msg(i));
    }

    assert_eq!(r.answers().len(), 10);
    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|l| l.kind == ActivityKind::Status));
}

#[test]
fn a_refusal_flood_does_not_stop_the_next_window_from_logging() {
    let r = rig();
    let msg = malformed_send(&r);
    for _ in 0..50 {
        r.exec.run(DEVICE, &msg);
    }
    r.clock.advance(Duration::from_secs(10 * 60 + 1));

    for _ in 0..50 {
        r.exec.run(DEVICE, &msg);
    }

    let lines = r.lines_of_log();
    let refusals = lines.iter().filter(|l| l.suppressed == 0).count();
    assert_eq!(refusals, 10, "five in each window: {lines:?}");
    assert_eq!(
        lines.iter().map(|l| l.suppressed).sum::<u32>(),
        45,
        "45 counted after the first window"
    );
}

// ── what a device or a peer supplies is bounded before it is logged ──────────

const MB3: usize = 3 * 1024 * 1024;

fn assert_log_is_short_and_has_none_of(r: &Rig, content: &str) {
    let raw = read_log(r);
    assert!(!raw.contains(content), "the content reached the log");
    for line in raw.lines() {
        assert!(
            line.len() <= MAX_LINE_BYTES,
            "a line of {} bytes",
            line.len()
        );
        serde_json::from_str::<ActivityEntry>(line).expect("every line is one entry");
    }
}

#[test]
fn a_3_mb_device_id_is_refused_malformed_unidentified_and_logged_as_one_short_oversized_line() {
    let r = rig();
    let msg = r.send(1, "hello").sign(&r.key);
    let huge = "Q".repeat(MB3);

    r.exec.run(&huge, &msg);

    assert_eq!(
        r.answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )],
        "an unidentified answer"
    );
    assert!(r.target.calls().is_empty());
    let raw = read_log(&r);
    assert_eq!(raw.lines().count(), 1, "{raw}");
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");
    let line = &r.lines_of_log()[0];
    assert_eq!(line.device_id, "<oversized>");
    assert_eq!(line.kind, ActivityKind::RefusedAction);
    assert_eq!(line.reason, Some(ActRefusal::Malformed));
    assert_eq!(line.action_id, "");
}

#[test]
fn a_3_mb_tag_is_refused_malformed_unidentified_and_never_logged() {
    let r = rig();
    let huge = "Q".repeat(MB3);
    let mut d = r.send(1, "hello");
    d.frame_tag = huge.clone();
    d.signed_tag = huge;
    r.target.open.lock().unwrap().insert(d.frame_tag.clone());

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )]
    );
    assert!(r.target.calls().is_empty(), "nothing was sent");
    assert_eq!(read_log(&r).lines().count(), 1);
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");
}

#[test]
fn a_3_mb_action_id_is_refused_malformed_never_echoed_and_logged_as_oversized() {
    let r = rig();
    let mut d = r.send(1, "hello");
    d.id = "Q".repeat(MB3);

    r.go(&d);

    assert_eq!(
        r.answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )],
        "the id is not echoed back"
    );
    assert_eq!(read_log(&r).lines().count(), 1);
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");
    assert_eq!(r.lines_of_log()[0].action_id, "<oversized>");
}

#[test]
fn control_characters_in_a_device_id_are_stripped_from_the_log_line() {
    let r = rig();
    let msg = r.send(1, "hello").sign(&r.key);

    r.exec.run("dev\n-1\r\u{7}\u{1b}x", &msg);

    assert_eq!(
        r.answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )]
    );
    let raw = read_log(&r);
    assert_eq!(raw.lines().count(), 1, "one entry, one line: {raw:?}");
    assert_eq!(r.lines_of_log()[0].device_id, "dev-1x");
}

#[test]
fn control_characters_in_a_tag_and_a_device_name_are_stripped_from_the_log_line() {
    let r = rig();
    r.target
        .standing
        .lock()
        .unwrap()
        .insert(DEVICE.into(), accepted(&r.key, "Ev\nil\r\u{7} Phone\u{1b}"));
    let mut d = r.send(1, "hello");
    d.frame_tag = "focus\n-\u{7}a\u{1b}".into();
    d.signed_tag = d.frame_tag.clone();

    r.go(&d);

    // A tag with a control character is never signed for, so it is a bad proof.
    assert_eq!(
        r.answers(),
        vec![(d.id.clone(), ActState::Refused, Some(ActRefusal::BadProof))]
    );
    let raw = read_log(&r);
    assert_eq!(raw.lines().count(), 1, "one entry, one line: {raw:?}");
    let line = &r.lines_of_log()[0];
    assert_eq!(line.tag, "focus-a");
    assert_eq!(line.device_name, "Evil Phone");
}

#[test]
fn a_device_id_of_128_characters_acts_and_one_of_129_is_refused_oversized() {
    let r = rig();
    let ok = "d".repeat(128);
    let long = "e".repeat(129);
    for dev in [&ok, &long] {
        r.target
            .standing
            .lock()
            .unwrap()
            .insert(dev.clone(), accepted(&r.key, DEVICE_NAME));
    }
    let mut at = r.send(1, "hello");
    at.device = ok.clone();
    at.signed_device = ok.clone();
    r.go(&at);
    assert_eq!(r.take_answers(), vec![received(&at)]);
    assert!(r
        .lines_of_log()
        .iter()
        .any(|l| l.device_id == ok && l.result == Some(ActState::Received)));

    r.clock.advance(Duration::from_secs(3));
    let mut over = r.send(2, "hello");
    over.device = long.clone();
    over.signed_device = long.clone();
    r.go(&over);

    assert_eq!(
        r.take_answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )]
    );
    assert_eq!(r.target.calls().len(), 1, "only the 128-character one ran");
    assert!(r
        .lines_of_log()
        .iter()
        .any(|l| l.device_id == "<oversized>"));
    assert_log_is_short_and_has_none_of(&r, &long);
}

#[test]
fn a_tag_of_up_to_256_characters_still_works_and_257_is_refused_malformed() {
    let r = rig();
    for (i, len) in [129usize, 200, 256].into_iter().enumerate() {
        let tag = "t".repeat(len);
        r.target.open.lock().unwrap().insert(tag.clone());
        r.clock.advance(Duration::from_secs(3));
        let mut d = r.send(i as u32, "hello");
        d.frame_tag = tag.clone();
        d.signed_tag = tag.clone();

        r.go(&d);

        assert_eq!(r.take_answers(), vec![received(&d)], "{len} characters");
        assert!(
            r.lines_of_log()
                .iter()
                .any(|l| l.action_id == d.id && l.tag == tag),
            "the whole tag is in its line ({len})"
        );
    }
    let tag = "t".repeat(257);
    r.target.open.lock().unwrap().insert(tag.clone());
    r.clock.advance(Duration::from_secs(3));
    let mut d = r.send(9, "hello");
    d.frame_tag = tag.clone();
    d.signed_tag = tag;

    r.go(&d);

    assert_eq!(
        r.take_answers(),
        vec![(
            String::new(),
            ActState::Refused,
            Some(ActRefusal::Malformed)
        )]
    );
    assert_eq!(
        r.target.calls().len(),
        3,
        "the 257-character tag was not sent"
    );
}

#[test]
fn an_action_id_of_64_bytes_is_echoed_and_logged_and_one_of_65_is_neither() {
    let r = rig();
    let mut at = r.send(1, "hello");
    at.id = "a".repeat(64);
    let mut over = r.send(2, "hello");
    over.id = "b".repeat(65);

    r.go(&at);
    r.go(&over);

    assert_eq!(
        r.answers(),
        vec![
            (
                "a".repeat(64),
                ActState::Refused,
                Some(ActRefusal::Malformed)
            ),
            (
                String::new(),
                ActState::Refused,
                Some(ActRefusal::Malformed)
            ),
        ]
    );
    let lines = r.lines_of_log();
    assert_eq!(lines[0].action_id, "a".repeat(64));
    assert_eq!(lines[1].action_id, "<oversized>");
}

#[test]
fn a_device_name_of_128_characters_is_logged_and_one_of_129_is_logged_as_oversized() {
    for (len, expect) in [
        (128usize, "n".repeat(128)),
        (129, "<oversized>".to_string()),
    ] {
        let r = rig();
        r.target
            .standing
            .lock()
            .unwrap()
            .insert(DEVICE.into(), accepted(&r.key, &"n".repeat(len)));
        let d = r.send(1, "hello");

        r.go(&d);

        assert_eq!(r.answers(), vec![received(&d)], "{len}");
        let line = r.lines_of_log().remove(0);
        assert_eq!(line.device_name, expect, "{len}");
    }
}

// ── an audit notice from the primary is not trusted with the log ─────────────

#[test]
fn an_audit_that_claims_an_outcome_reason_writes_nothing_so_no_line_outlives_the_others() {
    let r = rig();
    for reason in [
        ActRefusal::StoppedOnHost,
        ActRefusal::SessionEnded,
        ActRefusal::MayHaveReached,
    ] {
        r.exec.audit(DEVICE, TAG, &id(1), reason);
    }

    assert!(r.lines_of_log().is_empty(), "{:?}", r.lines_of_log());
    assert!(r.answers().is_empty());

    // An ordinary reason is written.
    r.exec.audit(DEVICE, TAG, &id(2), ActRefusal::NotAct);
    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].reason, Some(ActRefusal::NotAct));
    assert_eq!(lines[0].action_id, id(2));
}

#[test]
fn audit_notices_are_counted_past_five_a_window_like_any_refusal() {
    let r = rig();

    for i in 0..30 {
        r.exec.audit(DEVICE, TAG, &id(i), ActRefusal::BadProof);
    }

    assert_eq!(r.lines_of_log().len(), 5);
}

#[test]
fn an_audit_with_a_huge_tag_or_action_id_is_logged_bounded() {
    let r = rig();
    let huge = "Q".repeat(MB3);

    r.exec.audit(DEVICE, &huge, &huge, ActRefusal::BadProof);
    r.exec.audit(&huge, TAG, &id(1), ActRefusal::BadProof);

    let lines = r.lines_of_log();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        (lines[0].tag.as_str(), lines[0].action_id.as_str()),
        ("<oversized>", "<oversized>")
    );
    assert_eq!(lines[1].device_id, "<oversized>");
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");
}

// ── the 30 days: a flood never pushes what ran out of the log ────────────────

/// Every line about one of `ids`, as (id, kind, result, reason).
fn action_history(
    r: &Rig,
    ids: &[String],
) -> Vec<(String, ActivityKind, Option<ActState>, Option<ActRefusal>)> {
    r.lines_of_log()
        .into_iter()
        .filter(|l| ids.contains(&l.action_id))
        .map(|l| (l.action_id, l.kind, l.result, l.reason))
        .collect()
}

#[test]
fn a_hundred_thousand_forged_refusals_and_three_megabyte_fields_cannot_push_real_action_lines_out_of_the_log(
) {
    const CAP: u64 = 24 * 1024;
    let mut r = build_with_cap(Egress::Personal, false, CAP);

    // What really happened on this Mac: a message delivered, one taken back,
    // a stop, and one a Stop on the host dropped.
    let delivered = r.send(1, "delivered");
    r.go(&delivered);
    fire(&r, &delivered, DeviceOutcome::Delivered);
    r.clock.advance(Duration::from_secs(3));
    let taken_back = r.send(2, "taken back");
    r.go(&taken_back);
    fire(&r, &taken_back, DeviceOutcome::TakenBack);
    r.clock.advance(Duration::from_secs(3));
    let dropped = r.send(3, "dropped");
    r.go(&dropped);
    fire(&r, &dropped, DeviceOutcome::StoppedOnHost);
    let stop = r.stop(4, None);
    r.go(&stop);
    r.apply();
    let real: Vec<String> = [&delivered, &taken_back, &dropped, &stop]
        .iter()
        .map(|d| d.id.clone())
        .collect();
    let before = action_history(&r, &real);
    assert_eq!(before.len(), 8, "{before:?}");
    assert!(
        before
            .iter()
            .any(|l| l.3 == Some(ActRefusal::StoppedOnHost)),
        "{before:?}"
    );

    // Fields of 3 MB, as a device id, a tag and an action id.
    let huge = "Q".repeat(MB3);
    let stranger = r.send(10, "x").sign(&r.key);
    let mut with_tag = r.send(11, "x");
    with_tag.frame_tag = huge.clone();
    with_tag.signed_tag = huge.clone();
    let with_tag = with_tag.sign(&r.key);
    let mut with_id = r.send(12, "x");
    with_id.id = huge.clone();
    let with_id = with_id.sign(&r.key);
    for _ in 0..5 {
        r.exec.run(&huge, &stranger);
        r.exec.run(DEVICE, &with_tag);
        r.exec.run(DEVICE, &with_id);
    }
    r.exec.audit(&huge, &huge, &huge, ActRefusal::BadProof);
    assert!(
        read_log(&r).contains("<oversized>"),
        "the oversized fields were refused and said so"
    );
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");

    // A hundred thousand forged refusals over fifty windows: bad signatures
    // by the real device, invented devices, malformed ids, forged audit
    // notices, status reads.
    r.exec.set_reply(None);
    let bad_signature = r.send(20, "x").sign(&TestKey::new());
    let malformed = malformed_send(&r);
    for i in 0..100_000u32 {
        match i % 4 {
            0 => r.exec.run(&format!("ghost-{i}"), &stranger),
            1 => r.exec.run(DEVICE, &malformed),
            2 => r.exec.audit(
                &format!("ghost-{i}"),
                TAG,
                &id(1_000 + i),
                ActRefusal::RateLimited,
            ),
            _ => r.exec.run(&format!("ghost-{i}"), &status_msg(i)),
        }
        if i % 250 == 0 {
            r.exec.run(DEVICE, &bad_signature);
        }
        if i % 2_000 == 1_999 {
            r.clock.advance(Duration::from_secs(11 * 60));
        }
    }
    // One more window on, and one more call, so the last counts are written.
    r.clock.advance(Duration::from_secs(11 * 60));
    r.exec.audit(DEVICE, TAG, &id(999), ActRefusal::RateLimited);

    assert_eq!(
        action_history(&r, &real),
        before,
        "every action line is still there, as it was"
    );
    let size = std::fs::metadata(r.log.path()).unwrap().len();
    assert!(
        size <= CAP,
        "the log is {size} bytes, over its cap of {CAP}"
    );
    assert_log_is_short_and_has_none_of(&r, "QQQQQQQQ");
    for kind in [ActivityKind::RefusedAction, ActivityKind::Status] {
        assert!(
            r.lines_of_log()
                .iter()
                .any(|l| l.kind == kind && l.suppressed > 0),
            "what was left out is counted ({kind:?})"
        );
    }
}

// ── pictures: the satellite's own refusals ───────────────────────────────────

/// A send of `bytes` as one PNG, signed as `send_images` from the contract.
fn picture_send(r: &Rig, n: u32, bytes: &[u8]) -> ClientMsg {
    use crate::ipc::act::images::{DeviceActImage, ImageMediaType, ImageSource};
    use base64::engine::general_purpose::STANDARD;
    let text = "look";
    let body = format!(
        "nostromo-act-send-images/1\n1\nimage/png\tphoto\t{}\t{}\n{text}",
        bytes.len(),
        URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
    );
    let created = r.clock.wall_ms();
    let signed = canonical("send_images", DEVICE, HOST, TAG, &id(n), created, &body);
    ClientMsg::DeviceActSend {
        host: HOST.into(),
        tag: TAG.into(),
        text: text.into(),
        images: vec![DeviceActImage {
            media_type: ImageMediaType::Png,
            source: ImageSource::Photo,
            data: STANDARD.encode(bytes),
        }],
        proof: ActProof {
            action_id: id(n),
            created_at_ms: created,
            sig: r.key.sign(&signed),
        },
    }
}

/// A 1 x 1 PNG header padded to `len` bytes.
fn small_png(len: usize) -> Vec<u8> {
    let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    let crc = crate::ipc::act::images::crc32(&v[12..]);
    v.extend_from_slice(&crc.to_be_bytes());
    v.resize(len, 0x5A);
    v
}

fn set_kind(r: &Rig, kind: DeviceKind) {
    r.target.standing.lock().unwrap().insert(
        DEVICE.to_string(),
        Standing::Accepted {
            key: r.key.public(),
            name: DEVICE_NAME.into(),
            kind,
        },
    );
}

fn sent_pictures(r: &Rig) -> usize {
    r.target.calls().len()
}

#[test]
fn a_picture_send_that_finds_the_picture_directory_full_is_refused_rate_limited() {
    let r = rig();
    *r.target.send_mode.lock().unwrap() = SendMode::Full;

    r.exec.run(DEVICE, &picture_send(&r, 1, &small_png(300)));

    assert_eq!(
        r.answers(),
        vec![
            (id(1), ActState::Received, None),
            (id(1), ActState::Refused, Some(ActRefusal::RateLimited)),
        ]
    );
}

#[test]
fn a_picture_send_the_session_cannot_take_is_still_refused_session_ended() {
    let r = rig();
    *r.target.send_mode.lock().unwrap() = SendMode::Err;

    r.exec.run(DEVICE, &picture_send(&r, 1, &small_png(300)));

    assert_eq!(
        r.answers(),
        vec![
            (id(1), ActState::Received, None),
            (id(1), ActState::Refused, Some(ActRefusal::SessionEnded)),
        ]
    );
}

#[test]
fn a_picture_send_from_a_device_that_is_not_a_phone_is_refused_not_act_and_nothing_is_sent() {
    let r = rig();
    set_kind(&r, DeviceKind::Satellite);

    r.exec.run(DEVICE, &picture_send(&r, 1, &small_png(300)));

    assert_eq!(
        r.answers(),
        vec![(id(1), ActState::Refused, Some(ActRefusal::NotAct))]
    );
    assert_eq!(sent_pictures(&r), 0, "nothing reached the session");
}

#[test]
fn a_text_send_from_a_device_that_is_not_a_phone_is_unaffected() {
    let r = rig();
    set_kind(&r, DeviceKind::Satellite);
    let d = r.send(1, "just words");

    r.go(&d);

    assert_eq!(r.answers(), vec![received(&d)]);
    assert_eq!(r.target.calls().len(), 1);
}

#[test]
fn an_ipad_may_send_a_picture() {
    let r = rig();
    set_kind(&r, DeviceKind::Ipad);

    r.exec.run(DEVICE, &picture_send(&r, 1, &small_png(300)));

    assert_eq!(r.answers(), vec![(id(1), ActState::Received, None)]);
    assert_eq!(sent_pictures(&r), 1);
}
