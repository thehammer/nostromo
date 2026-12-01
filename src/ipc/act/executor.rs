//! A satellite runs one device action the primary forwarded (an uplink `act`
//! frame). The satellite has the last word: every check is made again here,
//! against this Mac's own acceptance record, its own pinned key and its own
//! clock, whatever the primary decided.
//!
//! In order, each refusal answered to the device (`act_reply`) and logged:
//! 1. this satellite is `personal` (a `work` one drops the frame and counts it);
//! 2. the verb is a send, a stop or a status read, with a well-formed action id;
//! 3. the device is accepted here (`not_accepted`, or `revoked` when the
//!    roster in force no longer lists it);
//! 4. the signature, over this satellite's **own** host name, against the
//!    pinned key (`bad_proof`): an action signed for another host fails;
//! 5. an action id already seen answers its recorded state and does nothing;
//! 6. freshness on this machine's clock (`expired`, `clock_skew`);
//! 7. this device's rate limits (`rate_limited`);
//! 8. the focus is open to devices (`focus_closed`) and the text rules;
//! 9. a durable `received` record, fsynced, **before** the session is touched;
//! 10. the send or the stop.
//!
//! A `received` record with no later state, found when the daemon starts, is
//! `lost`: reported so, and never acted on again.
//!
//! Nothing here logs or records message text.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::mpsc;
use tracing::{info, warn};

use super::acceptances::Standing;
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::proof::{self, PublicKey};
use super::rules::{check_fresh, check_text, Action, DeviceLimits};
use super::{
    ActKind, ActRefusal, ActState, ActivityEntry, ActivityKind, ACT_DEDUPE_TTL, ACT_MAX_STATUS_IDS,
};
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, ServerMsg};
use crate::ipc::session_manager::{DeviceOutcome, DeviceSender, OutcomeHook};

/// What a Stop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopResult {
    Stopped,
    NotRunning,
}

/// What the executor needs from the daemon it runs in. The production one is
/// the uplink's (acceptances, the forwarder's focus rules, the session
/// manager); tests give their own.
pub trait ActTarget: Send + Sync {
    /// Where `device_id` stands in this Mac's acceptance store.
    fn standing(&self, device_id: &str) -> Standing;
    /// The name this Mac knows a device by, for the log.
    fn device_name(&self, device_id: &str) -> Option<String>;
    /// May a device act on focus `tag`? Not for an unknown, sensitive or
    /// PHI-scoped focus, nor on a host that shares no transcripts.
    fn focus_open(&self, tag: &str) -> bool;
    /// The focus's label, redacted and at most 80 characters.
    fn focus_label(&self, tag: &str) -> Option<String>;
    /// Queue or write `text` to `tag`'s session as `sender`'s.
    fn send(
        &self,
        tag: &str,
        text: &str,
        sender: DeviceSender,
        on_outcome: OutcomeHook,
    ) -> anyhow::Result<()>;
    /// Stop `tag`'s running turn (only `turn_id`'s, when it names one).
    fn stop(
        &self,
        tag: &str,
        device_name: &str,
        turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult>;
}

/// Where the executor's answers go: the current uplink connection, if any.
pub type ReplyFn = Arc<dyn Fn(ServerMsg) + Send + Sync>;

/// An outcome of a device message, on its way from the session to the executor.
pub type OutcomeMsg = (String, String, DeviceOutcome);

#[derive(Debug, Clone)]
struct Seen {
    state: ActState,
    reason: Option<ActRefusal>,
    at_ms: u64,
    /// When the state last changed (monotonic), for forgetting it.
    changed: Instant,
    kind: ActKind,
    tag: String,
    device_name: String,
}

#[derive(Default)]
struct ExecState {
    /// By (device id, action id): the last state of every action seen in the
    /// last 10 minutes (reloaded from the log when the daemon starts).
    seen: HashMap<(String, String), Seen>,
    limits: HashMap<String, DeviceLimits>,
}

pub struct ActExecutor {
    host: String,
    egress: Egress,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    target: Arc<dyn ActTarget>,
    state: Mutex<ExecState>,
    /// Held for the whole of one `run`: actions never overlap, even across a
    /// reconnect (whose new worker may start while the old one finishes), so
    /// the dedupe check and the `received` record are one step.
    run_lock: Mutex<()>,
    reply: Mutex<Option<ReplyFn>>,
    outcomes: mpsc::UnboundedSender<OutcomeMsg>,
    /// `act` frames dropped because this satellite is a `work` one.
    work_drops: AtomicU64,
}

impl ActExecutor {
    /// An executor for host `host`. Actions the log says were received in the
    /// last 10 minutes are remembered; one with no later state is `lost`.
    /// The receiver carries device-message outcomes: hand it to
    /// [`Self::spawn_outcomes`] (or [`Self::apply_outcomes`] in a test).
    pub fn new(
        host: String,
        egress: Egress,
        clock: Arc<ActClock>,
        log: Arc<ActivityLog>,
        target: Arc<dyn ActTarget>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<OutcomeMsg>) {
        let (outcomes, rx) = mpsc::unbounded_channel();
        let exec = Arc::new(Self {
            host,
            egress,
            clock,
            log,
            target,
            state: Mutex::new(ExecState::default()),
            run_lock: Mutex::new(()),
            reply: Mutex::new(None),
            outcomes,
            work_drops: AtomicU64::new(0),
        });
        exec.reload();
        (exec, rx)
    }

    /// Where answers go from now on (`None`: the uplink is down; an answer
    /// then is dropped and the device asks with `DeviceActStatus`).
    pub fn set_reply(&self, reply: Option<ReplyFn>) {
        *self.reply.lock().unwrap() = reply;
    }

    /// `act` frames a `work` satellite dropped.
    pub fn work_drops(&self) -> u64 {
        self.work_drops.load(Ordering::Relaxed)
    }

    pub fn clock(&self) -> &Arc<ActClock> {
        &self.clock
    }

    /// The Device activity log it writes.
    pub fn log(&self) -> &Arc<ActivityLog> {
        &self.log
    }

    /// Hand outcomes from the session to the executor, on a task of their own.
    pub fn spawn_outcomes(self: &Arc<Self>, mut rx: mpsc::UnboundedReceiver<OutcomeMsg>) {
        let exec = Arc::clone(self);
        tokio::spawn(async move {
            while let Some((device_id, action_id, outcome)) = rx.recv().await {
                exec.on_outcome(&device_id, &action_id, outcome);
            }
        });
    }

    /// Apply every outcome waiting in `rx` now (tests).
    pub fn apply_outcomes(&self, rx: &mut mpsc::UnboundedReceiver<OutcomeMsg>) {
        while let Ok((device_id, action_id, outcome)) = rx.try_recv() {
            self.on_outcome(&device_id, &action_id, outcome);
        }
    }

    fn reload(&self) {
        let now_ms = self.clock.wall_ms();
        let horizon = now_ms.saturating_sub(ACT_DEDUPE_TTL.as_millis() as u64);
        let mono = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        for e in self.log.load() {
            let at_ms = e.ts.timestamp_millis().max(0) as u64;
            if at_ms < horizon || e.action_id.is_empty() || e.host != self.host {
                continue;
            }
            let Some(state) = e.result else {
                continue;
            };
            let key = (e.device_id.clone(), e.action_id.clone());
            // Only a `received` line opens an action (refusals before it were
            // never acted on, so they are not remembered); later lines move it on.
            if state == ActState::Received {
                let Some(kind) = kind_of(e.kind) else {
                    continue;
                };
                st.seen.entry(key).or_insert(Seen {
                    state,
                    reason: None,
                    at_ms,
                    changed: mono,
                    kind,
                    tag: e.tag.clone(),
                    device_name: e.device_name.clone(),
                });
            } else if let Some(seen) = st.seen.get_mut(&key) {
                if !seen.state.is_terminal() {
                    seen.state = state;
                    seen.reason = e.reason;
                    seen.at_ms = at_ms;
                }
            }
        }
        // Received (or queued) before the daemon stopped, and never more: lost.
        let mut lost = Vec::new();
        for ((device_id, action_id), seen) in st.seen.iter_mut() {
            if !seen.state.is_terminal() {
                seen.state = ActState::Lost;
                seen.reason = None;
                lost.push((device_id.clone(), action_id.clone(), seen.clone()));
            }
        }
        drop(st);
        for (device_id, action_id, seen) in lost {
            warn!(%action_id, "a device action received before a restart is lost");
            self.log_line(
                &device_id,
                &seen.device_name,
                &seen.tag,
                activity_kind(seen.kind, ActState::Lost),
                &action_id,
                ActState::Lost,
                None,
            );
        }
    }

    /// Run one `act` frame from the primary, for `device_id`.
    pub fn run(&self, device_id: &str, msg: &ClientMsg) {
        // A panic in an earlier run (a session write) poisons nothing that matters here.
        let _one_at_a_time = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        // 1. A work satellite is never sent one; if it is, it does nothing.
        if self.egress != Egress::Personal {
            self.work_drops.fetch_add(1, Ordering::Relaxed);
            warn!("a work satellite dropped a device action");
            return;
        }
        if let ClientMsg::DeviceActStatus { host, action_ids } = msg {
            return self.status(device_id, host, action_ids);
        }
        // 2. Only a send or a stop (slice 3 adds answers).
        let Some(action) = Action::of(msg) else {
            return self.refuse_unidentified(device_id, msg);
        };
        let action_id = action.proof.action_id.as_str();
        let name = self
            .target
            .device_name(device_id)
            .unwrap_or_else(|| device_id.to_string());
        let refuse = |reason: ActRefusal| {
            self.refuse(device_id, &name, &action, reason);
        };
        if !proof::is_action_id(action_id) {
            return refuse(ActRefusal::Malformed);
        }
        // 3. Accepted on this Mac, by its own record.
        let (key, name, kind): (PublicKey, String, DeviceKind) =
            match self.target.standing(device_id) {
                Standing::Accepted { key, name, kind } => (key, name, kind),
                Standing::NotAccepted => return refuse(ActRefusal::NotAccepted),
                Standing::Revoked => return refuse(ActRefusal::Revoked),
            };
        let refuse = |reason: ActRefusal| {
            self.refuse(device_id, &name, &action, reason);
        };
        // 4. Signed by the pinned key, for this host.
        if !action.verify(&key, device_id, &self.host) {
            return refuse(ActRefusal::BadProof);
        }
        // 5. Seen before: say how it stands, do nothing.
        let key_seen = (device_id.to_string(), action_id.to_string());
        let now = self.clock.mono();
        {
            let mut st = self.state.lock().unwrap();
            st.seen
                .retain(|_, s| now.saturating_duration_since(s.changed) < ACT_DEDUPE_TTL);
            if let Some(seen) = st.seen.get(&key_seen) {
                let (state, reason, at_ms) = (seen.state, seen.reason, seen.at_ms);
                drop(st);
                info!(%action_id, ?state, "a device action seen before: answered, not run");
                return self.answer(action_id, state, reason, at_ms);
            }
        }
        // 6. Fresh by this machine's clock.
        if let Err(reason) = check_fresh(action.proof.created_at_ms, self.clock.wall_ms()) {
            return refuse(reason);
        }
        // 7. This device's limits on this Mac.
        {
            let mut st = self.state.lock().unwrap();
            st.limits.retain(|_, l| !l.is_idle(now));
            let limits = st
                .limits
                .entry(device_id.to_string())
                .or_insert_with(|| DeviceLimits::new(now));
            if !limits.take_action(action.kind, now) {
                drop(st);
                return refuse(ActRefusal::RateLimited);
            }
        }
        // 8. The focus, then the text.
        if !self.target.focus_open(action.tag) {
            return refuse(ActRefusal::FocusClosed);
        }
        if let Some(text) = action.text {
            if let Err(reason) = check_text(text) {
                return refuse(reason);
            }
        }
        // 9. Recorded, durably, before anything is done.
        let at_ms = self.clock.wall_ms();
        let entry = self.entry(
            device_id,
            &name,
            action.tag,
            activity_kind(action.kind, ActState::Received),
            action_id,
            Some(ActState::Received),
            None,
        );
        if let Err(e) = self.log.append_durable(&entry) {
            warn!(%action_id, "a device action was refused: it could not be recorded: {e}");
            return refuse(ActRefusal::SessionEnded);
        }
        self.state.lock().unwrap().seen.insert(
            key_seen,
            Seen {
                state: ActState::Received,
                reason: None,
                at_ms,
                changed: now,
                kind: action.kind,
                tag: action.tag.to_string(),
                device_name: name.clone(),
            },
        );
        self.answer(action_id, ActState::Received, None, at_ms);
        // 10. Do it.
        match action.kind {
            ActKind::Send => {
                let outcomes = self.outcomes.clone();
                let (dev, act) = (device_id.to_string(), action_id.to_string());
                let hook = OutcomeHook::new(move |o| {
                    let _ = outcomes.send((dev.clone(), act.clone(), o));
                });
                let sender = DeviceSender {
                    device_id: device_id.to_string(),
                    device_name: name.clone(),
                    device_kind: kind,
                    action_id: action_id.to_string(),
                };
                let text = action.text.unwrap_or_default();
                if let Err(e) = self.target.send(action.tag, text, sender, hook) {
                    warn!(%action_id, "a device message could not be sent: {e:#}");
                    self.settle(
                        device_id,
                        action_id,
                        ActState::Refused,
                        Some(ActRefusal::SessionEnded),
                    );
                }
            }
            ActKind::Stop => {
                let state = match self.target.stop(action.tag, &name, action.turn_id) {
                    Ok(StopResult::Stopped) => (ActState::Stopped, None),
                    Ok(StopResult::NotRunning) => (ActState::NotRunning, None),
                    Err(e) => {
                        warn!(%action_id, "a device stop failed: {e:#}");
                        (ActState::Refused, Some(ActRefusal::SessionEnded))
                    }
                };
                self.settle(device_id, action_id, state.0, state.1);
            }
        }
    }

    /// A device message moved on in the session.
    fn on_outcome(&self, device_id: &str, action_id: &str, outcome: DeviceOutcome) {
        let (state, reason) = match outcome {
            DeviceOutcome::Queued => (ActState::Queued, None),
            DeviceOutcome::Delivered => (ActState::Delivered, None),
            DeviceOutcome::TakenBack => (ActState::TakenBack, None),
            DeviceOutcome::StoppedOnHost => (ActState::Refused, Some(ActRefusal::StoppedOnHost)),
            DeviceOutcome::SessionEnded => (ActState::Refused, Some(ActRefusal::SessionEnded)),
        };
        self.settle(device_id, action_id, state, reason);
    }

    /// Record a new state of a received action, log it and tell the device.
    /// Once an action has its last word, nothing changes it.
    fn settle(
        &self,
        device_id: &str,
        action_id: &str,
        state: ActState,
        reason: Option<ActRefusal>,
    ) {
        let at_ms = self.clock.wall_ms();
        let (kind, tag, name) = {
            let mut st = self.state.lock().unwrap();
            let Some(seen) = st
                .seen
                .get_mut(&(device_id.to_string(), action_id.to_string()))
            else {
                return;
            };
            if seen.state.is_terminal() || seen.state == state {
                return;
            }
            seen.state = state;
            seen.reason = reason;
            seen.at_ms = at_ms;
            seen.changed = self.clock.mono();
            (seen.kind, seen.tag.clone(), seen.device_name.clone())
        };
        self.log_line(
            device_id,
            &name,
            &tag,
            activity_kind(kind, state),
            action_id,
            state,
            reason,
        );
        self.answer(action_id, state, reason, at_ms);
    }

    /// Refuse `action` with `reason`: logged, told, and remembered only when it
    /// came signed by the accepted key (a forged one must not poison the id).
    fn refuse(&self, device_id: &str, name: &str, action: &Action<'_>, reason: ActRefusal) {
        let action_id = action.proof.action_id.as_str();
        warn!(%action_id, reason = reason.as_str(), "a device action was refused");
        self.log_line(
            device_id,
            name,
            action.tag,
            ActivityKind::RefusedAction,
            action_id,
            ActState::Refused,
            Some(reason),
        );
        self.answer(
            action_id,
            ActState::Refused,
            Some(reason),
            self.clock.wall_ms(),
        );
    }

    fn refuse_unidentified(&self, device_id: &str, msg: &ClientMsg) {
        let _ = msg;
        warn!("a device action of an unknown verb was refused");
        let name = self.target.device_name(device_id).unwrap_or_default();
        self.log_line(
            device_id,
            &name,
            "",
            ActivityKind::RefusedAction,
            "",
            ActState::Refused,
            Some(ActRefusal::Malformed),
        );
        self.answer(
            "",
            ActState::Refused,
            Some(ActRefusal::Malformed),
            self.clock.wall_ms(),
        );
    }

    /// One `DeviceActResult` per id asked about (at most 20), from this
    /// device's own actions only; `unknown` for an id never received here.
    fn status(&self, device_id: &str, host: &str, action_ids: &[String]) {
        let now = self.clock.mono();
        let answers: Vec<(String, ActState, Option<ActRefusal>, u64)> = {
            let mut st = self.state.lock().unwrap();
            let limits = st
                .limits
                .entry(device_id.to_string())
                .or_insert_with(|| DeviceLimits::new(now));
            if !limits.take_status(now) {
                return;
            }
            action_ids
                .iter()
                .take(ACT_MAX_STATUS_IDS)
                .map(
                    |id| match st.seen.get(&(device_id.to_string(), id.clone())) {
                        Some(s) => (id.clone(), s.state, s.reason, s.at_ms),
                        None => (id.clone(), ActState::Unknown, None, self.clock.wall_ms()),
                    },
                )
                .collect()
        };
        let _ = host;
        let name = self.target.device_name(device_id).unwrap_or_default();
        self.log_line(
            device_id,
            &name,
            "",
            ActivityKind::Status,
            "",
            ActState::Unknown,
            None,
        );
        for (id, state, reason, at_ms) in answers {
            self.answer(&id, state, reason, at_ms);
        }
    }

    /// A refusal the primary made for an action addressed here (its audit
    /// notice), for this Mac's Device activity log.
    pub fn audit(&self, device_id: &str, tag: &str, action_id: &str, reason: ActRefusal) {
        if self.egress != Egress::Personal {
            return;
        }
        let name = self.target.device_name(device_id).unwrap_or_default();
        self.log_line(
            device_id,
            &name,
            tag,
            ActivityKind::RefusedAction,
            action_id,
            ActState::Refused,
            Some(reason),
        );
    }

    fn answer(&self, action_id: &str, state: ActState, reason: Option<ActRefusal>, at_ms: u64) {
        let msg = ServerMsg::DeviceActResult {
            action_id: action_id.to_string(),
            host: self.host.clone(),
            state,
            reason,
            at_ms,
            server_time_ms: self.clock.wall_ms(),
        };
        let reply = self.reply.lock().unwrap().clone();
        match reply {
            Some(reply) => reply(msg),
            None => warn!(%action_id, "ack_dropped: no uplink to answer a device action on"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn entry(
        &self,
        device_id: &str,
        device_name: &str,
        tag: &str,
        kind: ActivityKind,
        action_id: &str,
        result: Option<ActState>,
        reason: Option<ActRefusal>,
    ) -> ActivityEntry {
        ActivityEntry {
            ts: self.clock.now_utc(),
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
            host: self.host.clone(),
            tag: tag.to_string(),
            focus_label: (!tag.is_empty())
                .then(|| self.target.focus_label(tag))
                .flatten(),
            kind,
            action_id: action_id.to_string(),
            result,
            reason,
            suppressed: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn log_line(
        &self,
        device_id: &str,
        device_name: &str,
        tag: &str,
        kind: ActivityKind,
        action_id: &str,
        state: ActState,
        reason: Option<ActRefusal>,
    ) {
        let result = (state != ActState::Unknown).then_some(state);
        let entry = self.entry(device_id, device_name, tag, kind, action_id, result, reason);
        self.log.append(&entry);
    }
}

/// The log kind of an action's line in `state`.
fn activity_kind(kind: ActKind, state: ActState) -> ActivityKind {
    match (kind, state) {
        (_, ActState::Refused) => ActivityKind::RefusedAction,
        (ActKind::Send, _) => ActivityKind::SentMessage,
        (ActKind::Stop, _) => ActivityKind::StoppedTurn,
    }
}

/// The action kind of a `received` line (`None`: not an action's line).
fn kind_of(kind: ActivityKind) -> Option<ActKind> {
    match kind {
        ActivityKind::SentMessage => Some(ActKind::Send),
        ActivityKind::StoppedTurn => Some(ActKind::Stop),
        ActivityKind::RefusedAction | ActivityKind::AnsweredQuestion | ActivityKind::Status => None,
    }
}
