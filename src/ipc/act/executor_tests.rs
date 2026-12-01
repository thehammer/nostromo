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
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::executor::{ActExecutor, ActTarget, OutcomeMsg, StopResult};
use super::proof::testing::TestKey;
use super::{ActKind, ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, QueueResultCode, ServerMsg};
use crate::ipc::session_manager::{
    DeviceSender, InterruptOutcome, OutcomeHook, QueueVerb, SessionManager,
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
    /// A real session behind the fake, when a test needs real outcomes.
    manager: Option<Mutex<SessionManager>>,
    /// The session's queue entry id of each forwarded message, by action id.
    entry_ids: Mutex<HashMap<String, String>>,
}

impl Target {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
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

    fn send(
        &self,
        tag: &str,
        text: &str,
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
        self.hooks
            .lock()
            .unwrap()
            .insert(sender.action_id.clone(), on_outcome.clone());
        let mode = *self.send_mode.lock().unwrap();
        match mode {
            SendMode::Panic => panic!("the session write panicked"),
            SendMode::Err => return Err(anyhow::anyhow!("the session is gone")),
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
        manager: manager.map(Mutex::new),
        entry_ids: Mutex::new(HashMap::new()),
    })
}

fn build(egress: Egress, with_session: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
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
            },
            ActKind::Stop => ClientMsg::DeviceActStop {
                host: self.frame_host.clone(),
                tag: self.frame_tag.clone(),
                turn_id: self.turn_id.clone(),
                proof,
            },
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

fn written_texts(stdin: &Path) -> Vec<String> {
    std::fs::read_to_string(stdin)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|f| f["type"] == "user")
        .filter_map(|f| f["message"]["content"].as_str().map(str::to_owned))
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
        vec![(d.id.clone(), ActState::Lost, None)],
        "asked after the restart: lost"
    );

    exec2.run(DEVICE, &d.sign(&key));
    assert_eq!(
        answers(&replies2),
        vec![(d.id.clone(), ActState::Lost, None)],
        "sent again: lost"
    );
    assert!(
        target2.calls().is_empty(),
        "never run again: {:?}",
        target2.calls()
    );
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
