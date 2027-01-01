//! The primary's side of device actions: the first layer of checks, the
//! forward to a personal satellite, and the way back.
//!
//! A paired device's `DeviceActSend` / `DeviceActStop` is checked here, in
//! order, each refusal answered to the device at once (`refused` and a
//! reason): the device holds Act (`not_act`); the host is connected
//! (`host_unreachable`) and is not a `work` host (`egress_metadata`); the
//! host accepted the device's current key (`not_accepted`); the text rules
//! (`too_long`, `malformed`, `slash_command`); the action id (`malformed`);
//! the pictures of a send (`too_many_images`, `malformed`, `image_too_large`,
//! `image_unreadable`: decoded to be verified, never kept); the signature
//! against the registry's key, for the host named (`bad_proof`); freshness on the primary's clock (`expired`,
//! `clock_skew`); and the device's rate limits across every host, a send's
//! picture bytes included (`rate_limited`). An action id already forwarded (and not yet forgotten)
//! is forwarded again as it is, without spending a message token: the
//! satellite answers how it stands. The satellite checks everything again.
//!
//! A refusal that names a connected personal host is also sent to that host
//! (`DeviceActAudit`) for its Device activity log, and the primary logs it in
//! its own.
//!
//! **A decide for the primary's own session** is the one action the primary
//! runs itself (`docs/device-decisions.md`, "On the primary"): the same
//! [`ActExecutor`] a satellite runs, over a target whose standing is "holds Act
//! now" and whose gate is the primary's own (its switch, its sensitive tags,
//! its PHI list). The gate order and the refusal words are the satellite's by
//! construction. Every other verb for the primary's own sessions stays
//! `host_unreachable`: the primary has no host record for itself.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::acceptances::Standing;
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::decide::{DecisionsGate, DeviceDecide, DeviceDecideResult};
use super::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
use super::images;
use super::proof;
use super::rules::{check_fresh_for, check_text, Action, DeviceLimits};
use super::{
    ActKind, ActRefusal, ActState, ActivityEntry, ActivityKind, ACT_DEDUPE_TTL, ACT_MAX_RESENDS,
    ACT_MAX_STATUS_IDS, ACT_OUTSTANDING_TTL,
};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::data::perri_curation::handle::{Applied, QueueOp, QueueOpError};
use crate::data::perri_curation::SetBy;
use crate::ipc::chat_safe::{self, QUESTION_TEXT_CAP};
use crate::ipc::decisions::DecisionRegistry;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, DeviceApproveAnswer, HostUnavailableReason, ServerMsg};
use crate::ipc::router::{new_request_id, Bucket, Router, SatelliteRecord, Verdict};
use crate::ipc::session_manager::{DeviceSender, OutcomeHook};

/// How long a status read waits for the satellite's answers.
const STATUS_TTL: Duration = Duration::from_secs(30);

/// Why an `act_reply` from a satellite was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActReplyDrop {
    /// No action of that id is outstanding (or asked about) for any host.
    Unknown,
    /// The id is another host's.
    ForeignHost,
    /// The record is a `work` satellite: it is never sent an action.
    WorkHost,
    /// Not a `DeviceActResult`.
    WrongVariant,
    /// Its `host` field is not the record's name.
    WrongHostField,
}

/// Counts of dropped replies, by why (never content).
#[derive(Debug, Default)]
pub struct ActReplyDrops {
    pub unknown: AtomicU64,
    pub foreign_host: AtomicU64,
    pub work_host: AtomicU64,
    pub wrong_variant: AtomicU64,
    pub wrong_host_field: AtomicU64,
}

impl ActReplyDrops {
    fn count(&self, why: ActReplyDrop) {
        let c = match why {
            ActReplyDrop::Unknown => &self.unknown,
            ActReplyDrop::ForeignHost => &self.foreign_host,
            ActReplyDrop::WorkHost => &self.work_host,
            ActReplyDrop::WrongVariant => &self.wrong_variant,
            ActReplyDrop::WrongHostField => &self.wrong_host_field,
        };
        c.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self, why: ActReplyDrop) -> u64 {
        match why {
            ActReplyDrop::Unknown => &self.unknown,
            ActReplyDrop::ForeignHost => &self.foreign_host,
            ActReplyDrop::WorkHost => &self.work_host,
            ActReplyDrop::WrongVariant => &self.wrong_variant,
            ActReplyDrop::WrongHostField => &self.wrong_host_field,
        }
        .load(Ordering::Relaxed)
    }
}

/// A picture send may be sent again at most this often (a text send:
/// [`ACT_MAX_RESENDS`]).
const ACT_MAX_PICTURE_RESENDS: u32 = 2;

/// An action forwarded to a satellite and not yet forgotten.
#[derive(Debug, Clone)]
struct ActOutstanding {
    device_id: String,
    host: String,
    kind: ActKind,
    /// Forgotten after this (15 minutes after the forward, or 10 after its
    /// last word).
    expires: Instant,
    last: Option<ActState>,
    resends: u32,
    /// An unsigned auto-mode off: the one action besides a decide whose result
    /// a work host may give.
    off: bool,
}

impl ActOutstanding {
    /// Still to be remembered: inside its time, or answered with something
    /// short of a last word (queued behind a long turn), which must still
    /// reach the device when it ends however long that takes.
    fn is_open(&self, now: Instant) -> bool {
        self.expires > now || self.last.is_some_and(|s| !s.is_terminal())
    }
}

#[derive(Default)]
struct RouterState {
    out: HashMap<String, ActOutstanding>,
    /// Ids a status read asked a host about: (host, action id) to the device.
    status: HashMap<(String, String), (String, Instant)>,
    limits: HashMap<String, DeviceLimits>,
    /// Refusal lines (and audit notices) per device: a flood is counted, not
    /// written line by line.
    audits: HashMap<String, Bucket>,
    /// Refusals of each device counted since its last logged one.
    suppressed: HashMap<String, u32>,
    /// By (device id, action id): an approve this primary refused before it was
    /// ever forwarded, and the reason. Final, like an answered action: the same
    /// signed frame sent again (after the host reconnected, or reported the
    /// device accepted again) is told the same refusal and is never forwarded.
    /// Kept [`ACT_DEDUPE_TTL`] (10 minutes) though a proof is good for 60 s.
    refused_approves: HashMap<(String, String), (ActRefusal, Instant)>,
}

/// The most refused approves the primary remembers at once for ONE device.
/// A device that floods refusals pushes out only its own older entries, never
/// another device's. The satellite's signed-before-open check remains the
/// backstop for an entry that was pushed out: it refuses a replayed Allow that
/// was signed before the card was last offered, whatever this store says.
const MAX_REFUSED_APPROVES_PER_DEVICE: usize = 256;

/// What the router needs from the hub it belongs to.
pub trait ActHub {
    /// The key a device holds Act with (`None`: no Act).
    fn act_key(&self, device_id: &str) -> Option<proof::PublicKey>;
    /// The device's name, for the log.
    fn device_name(&self, device_id: &str) -> Option<String>;
    /// The kind of device `device_id` is (`None`: unknown).
    fn device_kind(&self, device_id: &str) -> Option<crate::ipc::devices::DeviceKind>;
    /// Did `host`'s last report accept `device_id` under its current key?
    fn host_accepts(&self, host: &str, device_id: &str) -> bool;
    /// The host table.
    fn router(&self) -> &Router;
    /// Send `msg` to every live connection of `device_id`.
    fn send_to_device(&self, device_id: &str, msg: ServerMsg);
    /// Was the watch `device_id` served the card `card_id` with `card_digest`
    /// as Allow-able by this primary, through its own wrist rule, on an attach
    /// to `host` that is still open?
    fn wrist_passed(&self, device_id: &str, host: &str, card_id: &str, card_digest: &str) -> bool;
    /// The build `device_id` reported in its `Hello` to this primary, if it is
    /// connected and did. Information only: it rides on the forwarded frame,
    /// never in the device's signed payload.
    fn client_build(&self, _device_id: &str) -> Option<crate::ipc::client_build::ClientBuild> {
        None
    }
}

pub struct ActRouter {
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    state: Mutex<RouterState>,
    /// The primary's own decisions, once installed (`install_local_decisions`).
    local: OnceLock<LocalDecide>,
    /// The primary's own auto mode, once installed: what an off naming this
    /// Mac turns off.
    local_auto: OnceLock<LocalAutoOff>,
    pub drops: ActReplyDrops,
}

/// Where the primary's focuses stand for decisions from devices, in the one
/// gate order of `docs/device-decisions.md`: the switch (`SwitchedOff`), then
/// sensitive and PHI-protected (`FocusClosed`). The device's standing is the
/// caller's step.
pub type FocusDecisionsGate = Arc<dyn Fn(&str) -> DecisionsGate + Send + Sync>;

/// How the primary applies a device's change to the Perri queue: the daemon's
/// `HiddenStoreHandle::apply`, run to its answer. `PerriOff` when the queue is
/// not running. Called from the executor's synchronous run, so it must not
/// need the thread it is called on.
pub type PerriQueueApply =
    Arc<dyn Fn(QueueOp, SetBy) -> Result<Applied, QueueOpError> + Send + Sync>;

/// What the primary needs to answer a decision of its own sessions: its host
/// name (what `Welcome.host` tells a network peer), the registry the sessions'
/// MCP tool raises decisions in, and its own gate.
#[derive(Clone)]
pub struct LocalDecisions {
    pub host: String,
    pub registry: Arc<Mutex<DecisionRegistry>>,
    pub gate: FocusDecisionsGate,
    /// How a device's change to the Perri queue is applied here; `None`: the
    /// queue is not running (`perri_off`).
    pub perri_queue: Option<PerriQueueApply>,
}

/// How a device turns off auto mode on the primary itself: `off(device id,
/// device name, action id)`.
pub struct LocalAutoOff {
    pub host: String,
    pub off: LocalAutoOffFn,
}

pub type LocalAutoOffFn = Arc<dyn Fn(&str, &str, &str) -> Result<(), ActRefusal> + Send + Sync>;

/// The most auto-mode offs of one device the primary waits for at once.
const MAX_OFFS_PER_DEVICE: usize = 32;

/// Who the executor's target answers for while one frame runs.
type LocalWho = (proof::PublicKey, String, DeviceKind);

/// The executor's target on the primary: a device "holds Act now" (the
/// router's own check, set for the frame being run) is accepted; the gate and
/// the registry are the primary's. Everything but a decide is refused by the
/// router before it gets here, so the rest of the target does nothing.
struct LocalTarget {
    registry: Arc<Mutex<DecisionRegistry>>,
    gate: FocusDecisionsGate,
    perri_queue: Option<PerriQueueApply>,
    who: Mutex<Option<LocalWho>>,
}

impl ActTarget for LocalTarget {
    fn standing(&self, _device_id: &str) -> Standing {
        match self.who.lock().unwrap().clone() {
            Some((key, name, kind)) => Standing::Accepted { key, name, kind },
            None => Standing::NotAccepted,
        }
    }
    fn device_name(&self, _device_id: &str) -> Option<String> {
        self.who.lock().unwrap().as_ref().map(|(_, n, _)| n.clone())
    }
    fn focus_open(&self, _tag: &str) -> bool {
        false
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
    fn focus_label(&self, _tag: &str) -> Option<String> {
        None
    }
    fn decision_gate(&self, tag: &str, _device_id: &str) -> DecisionsGate {
        (self.gate)(tag)
    }
    fn decide(&self, req: &DeviceDecide<'_>, _device_id: &str) -> DeviceDecideResult {
        // The gate is judged again under the registry's lock, just before the
        // answer applies (it reads a registry snapshot, never the session
        // manager's lock).
        self.registry
            .lock()
            .unwrap()
            .answer_from_device_if(req, &|tag| (self.gate)(tag) == DecisionsGate::Open)
    }
    fn perri_queue_here(&self) -> bool {
        true
    }
    fn perri_queue(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        match &self.perri_queue {
            Some(apply) => apply(op, actor),
            None => Err(QueueOpError::PerriOff),
        }
    }
    fn send(
        &self,
        _tag: &str,
        _text: &str,
        _images: &[super::images::CheckedImage],
        _sender: DeviceSender,
        _on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        anyhow::bail!("the primary runs no device send")
    }
    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        anyhow::bail!("the primary runs no device stop")
    }
}

/// The primary's executor of its own decisions and the replies it gave.
struct LocalDecide {
    host: String,
    executor: Arc<ActExecutor>,
    target: Arc<LocalTarget>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    /// Held for the whole of one run, so the standing and the replies are one
    /// frame's.
    one: Mutex<()>,
}

impl LocalDecide {
    /// Run one frame as `device_id`, standing as `who`; the replies it gave.
    fn run(&self, device_id: &str, who: LocalWho, msg: &ClientMsg) -> Vec<ServerMsg> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        *self.target.who.lock().unwrap() = Some(who);
        self.executor.run(device_id, msg);
        *self.target.who.lock().unwrap() = None;
        std::mem::take(&mut *self.replies.lock().unwrap())
    }
}

impl ActRouter {
    pub fn new(clock: Arc<ActClock>, log: Arc<ActivityLog>) -> Self {
        Self {
            clock,
            log,
            state: Mutex::new(RouterState::default()),
            local: OnceLock::new(),
            local_auto: OnceLock::new(),
            drops: ActReplyDrops::default(),
        }
    }

    /// Let the primary answer decisions its own sessions raised (once; a second
    /// call changes nothing). Without it a decide for the primary is refused
    /// `host_unreachable` like every other verb.
    pub fn install_local_decisions(&self, d: LocalDecisions) {
        let target = Arc::new(LocalTarget {
            registry: d.registry,
            gate: d.gate,
            perri_queue: d.perri_queue,
            who: Mutex::new(None),
        });
        let (executor, _outcomes) = ActExecutor::new(
            d.host.clone(),
            Egress::Personal,
            Arc::clone(&self.clock),
            Arc::clone(&self.log),
            Arc::clone(&target) as Arc<dyn ActTarget>,
        );
        let replies: Arc<Mutex<Vec<ServerMsg>>> = Arc::default();
        let sink = Arc::clone(&replies);
        executor.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
        let _ = self.local.set(LocalDecide {
            host: d.host,
            executor,
            target,
            replies,
            one: Mutex::new(()),
        });
    }

    /// Let an auto-mode off that names this Mac apply here (the first call wins).
    pub fn install_local_auto_off(&self, off: LocalAutoOff) {
        let _ = self.local_auto.set(off);
    }

    /// The name the primary answers decisions under (`Welcome.host`), if it does.
    pub fn local_host(&self) -> Option<&str> {
        self.local.get().map(|l| l.host.as_str())
    }

    pub fn clock(&self) -> &Arc<ActClock> {
        &self.clock
    }

    /// The Device activity log it writes.
    pub fn log(&self) -> &Arc<ActivityLog> {
        &self.log
    }

    /// Outstanding actions (tests, diagnostics).
    pub fn outstanding(&self) -> usize {
        self.state.lock().unwrap().out.len()
    }

    /// A paired device's `DeviceActSend`, `DeviceActStop` or `DeviceActStatus`.
    pub fn handle(&self, hub: &dyn ActHub, device_id: &str, msg: &ClientMsg) {
        if let ClientMsg::DeviceActStatus { host, action_ids } = msg {
            return self.status(hub, device_id, host, action_ids, msg);
        }
        if let ClientMsg::DevicePerriAutoOff {
            host, action_id, ..
        } = msg
        {
            return self.perri_auto_off(hub, device_id, host, action_id);
        }
        let Some(action) = Action::of(msg) else {
            return;
        };
        // A decide for the primary's own session, and a change to the Perri
        // queue, run here; any other verb for it falls through to
        // `host_unreachable`.
        if let Some(local) = self.local.get().filter(|l| {
            matches!(action.kind, ActKind::Decide | ActKind::PerriQueue) && action.host == l.host
        }) {
            return self.run_local(hub, local, device_id, &action, msg);
        }
        // The queue's states live on the primary only: a change naming any
        // other host is never forwarded.
        if action.kind == ActKind::PerriQueue {
            self.remember_refused_approve(device_id, &action, ActRefusal::HostUnreachable);
            return self.refuse(hub, device_id, &action, ActRefusal::HostUnreachable);
        }
        // An approve or a decide refused before is refused again, whatever has
        // changed since: a refusal is for good.
        if let Some(reason) = self.refused_approve(device_id, &action) {
            return self.refuse(hub, device_id, &action, reason);
        }
        if let Err(reason) = self.check_and_forward(hub, device_id, &action, msg) {
            self.remember_refused_approve(device_id, &action, reason);
            self.refuse(hub, device_id, &action, reason);
        }
    }

    /// A decide for the primary's own session: the device holds Act now (else
    /// `not_act`), then the executor's gate order. A refusal made before the
    /// executor is final, as for any approve; the executor's own are written to
    /// the same Device activity log and answered to the device.
    fn run_local(
        &self,
        hub: &dyn ActHub,
        local: &LocalDecide,
        device_id: &str,
        action: &Action<'_>,
        msg: &ClientMsg,
    ) {
        if let Some(reason) = self.refused_approve(device_id, action) {
            return self.refuse(hub, device_id, action, reason);
        }
        let Some(key) = hub.act_key(device_id) else {
            // A change to the queue names the standing it needs: the primary's
            // acceptance of the device.
            let reason = match action.kind {
                ActKind::PerriQueue => ActRefusal::NotAccepted,
                _ => ActRefusal::NotAct,
            };
            self.remember_refused_approve(device_id, action, reason);
            return self.refuse(hub, device_id, action, reason);
        };
        self.run_local_frame(hub, local, device_id, key, msg);
    }

    /// Run `msg` in the primary's executor as the device holding `key`, and
    /// send the device what it answered.
    fn run_local_frame(
        &self,
        hub: &dyn ActHub,
        local: &LocalDecide,
        device_id: &str,
        key: proof::PublicKey,
        msg: &ClientMsg,
    ) {
        let name = hub
            .device_name(device_id)
            .unwrap_or_else(|| device_id.to_string());
        let kind = hub.device_kind(device_id).unwrap_or(DeviceKind::Unknown);
        for reply in local.run(device_id, (key, name, kind), msg) {
            hub.send_to_device(device_id, reply);
        }
    }

    /// The reason this approve or decide was refused here before, if it was.
    fn refused_approve(&self, device_id: &str, action: &Action<'_>) -> Option<ActRefusal> {
        if !is_final_on_refusal(action.kind) {
            return None;
        }
        let now = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        st.refused_approves.retain(|_, (_, until)| *until > now);
        st.refused_approves
            .get(&(device_id.to_string(), action.proof.action_id.clone()))
            .map(|(reason, _)| *reason)
    }

    /// Make a refusal of an approve or a decide final. Not a refusal of a signature that
    /// did not verify (it settles nothing about the id), and not one of an
    /// action that is already out with a satellite (that one has its own last
    /// word, which the satellite gives).
    fn remember_refused_approve(&self, device_id: &str, action: &Action<'_>, reason: ActRefusal) {
        if !is_final_on_refusal(action.kind) || reason == ActRefusal::BadProof {
            return;
        }
        let now = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        if st.out.contains_key(&action.proof.action_id) {
            return;
        }
        st.refused_approves.retain(|_, (_, until)| *until > now);
        let own = st
            .refused_approves
            .keys()
            .filter(|(d, _)| d == device_id)
            .count();
        if own >= MAX_REFUSED_APPROVES_PER_DEVICE {
            if let Some(oldest) = st
                .refused_approves
                .iter()
                .filter(|((d, _), _)| d == device_id)
                .min_by_key(|(_, (_, until))| *until)
                .map(|(k, _)| k.clone())
            {
                st.refused_approves.remove(&oldest);
            }
        }
        st.refused_approves
            .entry((device_id.to_string(), action.proof.action_id.clone()))
            .or_insert((reason, now + ACT_DEDUPE_TTL));
    }

    /// The unsigned auto-mode off, from any paired iPhone or iPad, View or Act,
    /// for a personal or a work host (or this Mac): the kind rule, the host
    /// connected, then forwarded with the device's name. No proof, no
    /// acceptance and no allowance: it can only stop auto mode.
    fn perri_auto_off(&self, hub: &dyn ActHub, device_id: &str, host: &str, action_id: &str) {
        let name = hub.device_name(device_id).unwrap_or_default();
        let done = |state, reason: Option<ActRefusal>| {
            let now_ms = self.clock.wall_ms();
            let answered = state == ActState::Answered;
            hub.send_to_device(
                device_id,
                ServerMsg::DeviceActResult {
                    action_id: bounded(action_id),
                    host: bounded(host),
                    state,
                    reason,
                    at_ms: now_ms,
                    server_time_ms: now_ms,
                    by: answered.then(|| name.clone()),
                    choice: answered.then(|| "off".to_string()),
                    revision: None,
                    run_id: None,
                    tag: None,
                },
            );
        };
        let refuse = |reason: ActRefusal| {
            warn!(host = %bounded(host), reason = reason.as_str(), "an auto-mode off was refused on the primary");
            done(ActState::Refused, Some(reason));
        };
        if !hub
            .device_kind(device_id)
            .is_some_and(|k| k.rules().may_stop_standing_permission)
        {
            return refuse(ActRefusal::KindNotAllowed);
        }
        if !proof::is_action_id(action_id) {
            return refuse(ActRefusal::Malformed);
        }
        if let Some(local) = self.local_auto.get().filter(|l| l.host == host) {
            return match (local.off)(device_id, &name, action_id) {
                Ok(()) => done(ActState::Answered, None),
                Err(reason) => refuse(reason),
            };
        }
        if hub.router().host_egress(host).is_none() {
            return refuse(ActRefusal::HostUnreachable);
        }
        let now = self.clock.mono();
        {
            let mut st = self.state.lock().unwrap();
            st.out.retain(|_, o| o.is_open(now));
            match st.out.get(action_id) {
                Some(o) if o.device_id != device_id || o.host != host || !o.off => {
                    drop(st);
                    return refuse(ActRefusal::Malformed);
                }
                // Forwarded again: the satellite says what the first came to.
                Some(_) => {}
                None => {
                    // An off spends no allowance, so what is kept for one is
                    // bounded here: the device's oldest makes room.
                    let mut own: Vec<(Instant, String)> = st
                        .out
                        .iter()
                        .filter(|(_, o)| o.off && o.device_id == device_id)
                        .map(|(id, o)| (o.expires, id.clone()))
                        .collect();
                    if own.len() >= MAX_OFFS_PER_DEVICE {
                        own.sort();
                        st.out.remove(&own[0].1);
                    }
                    st.out.insert(
                        action_id.to_string(),
                        ActOutstanding {
                            device_id: device_id.to_string(),
                            host: host.to_string(),
                            kind: ActKind::PerriAuto,
                            expires: now + ACT_OUTSTANDING_TTL,
                            last: None,
                            resends: 0,
                            off: true,
                        },
                    );
                }
            }
        }
        let msg = ClientMsg::DevicePerriAutoOff {
            host: host.to_string(),
            action_id: action_id.to_string(),
            device_name: Some(name.clone()),
        };
        if let Err(reason) = self.forward(hub, device_id, host, &msg) {
            self.state.lock().unwrap().out.remove(action_id);
            refuse(reason);
        }
    }

    fn check_and_forward(
        &self,
        hub: &dyn ActHub,
        device_id: &str,
        action: &Action<'_>,
        msg: &ClientMsg,
    ) -> Result<(), ActRefusal> {
        let key = hub.act_key(device_id).ok_or(ActRefusal::NotAct)?;
        // Perri's verbs come from an iPhone or iPad over the paired socket: a
        // watch (or any kind with wrist limits) is refused, closed.
        if matches!(action.kind, ActKind::PerriStart | ActKind::PerriDecide)
            && hub
                .device_kind(device_id)
                .is_none_or(|k| k.rules().wrist_limits || k.rules().read_only)
        {
            return Err(ActRefusal::NotAct);
        }
        if action.kind == ActKind::PerriAuto
            && !hub
                .device_kind(device_id)
                .is_some_and(|k| k.rules().may_arm_standing_permission)
        {
            return Err(ActRefusal::KindNotAllowed);
        }
        if action.kind == ActKind::SessionCreate
            && !hub
                .device_kind(device_id)
                .is_some_and(|k| k.rules().may_start_sessions)
        {
            return Err(ActRefusal::KindNotAllowed);
        }
        match hub.router().host_egress(action.host) {
            None => return Err(ActRefusal::HostUnreachable),
            // A work host takes a decision's answer and no other signed verb.
            Some(Egress::Work) if action.kind != ActKind::Decide => {
                return Err(ActRefusal::EgressMetadata)
            }
            Some(Egress::Work | Egress::Personal) => {}
        }
        if !hub.host_accepts(action.host, device_id) {
            return Err(ActRefusal::NotAccepted);
        }
        if let Some(text) = action.text {
            check_text(text)?;
        }
        // The pictures are decoded only to be verified: their sizes, headers
        // and digests (the signature covers the digests). The frame is
        // forwarded as it came; no copy of the bytes is kept.
        let checked = images::check(action.images)?;
        // Pictures come from an iPhone or iPad only: any other kind of device
        // (a watch, once one can hold Act) is refused `not_act`, closed.
        if !checked.is_empty()
            && !hub
                .device_kind(device_id)
                .is_some_and(images::kind_may_send_pictures)
        {
            return Err(ActRefusal::NotAct);
        }
        let image_bytes: u64 = checked.iter().map(|i| i.bytes.len() as u64).sum();
        let action = &action.with_checked(&checked);
        action.check_shape()?;
        if !action.verify(&key, device_id, action.host) {
            return Err(ActRefusal::BadProof);
        }
        let fresh = check_fresh_for(
            action.kind,
            action.proof.created_at_ms,
            self.clock.wall_ms(),
        );
        // A create already passed on is answered from the satellite's record
        // however old its signature has grown: told `expired`, a phone would
        // sign a second one for a session that may have started.
        if action.kind != ActKind::SessionCreate {
            fresh?;
        }

        // A watch's Allow only for a card this primary served it as Allow-able
        // after running the wrist rule itself: a satellite on an older daemon
        // applies a phone's limits, and the wrist limit must not depend on it.
        // Everything else (a Deny, a phone's Allow) is the satellite's to judge.
        let wrist_refused = action.approve.is_some_and(|a| {
            a.answer != DeviceApproveAnswer::Deny
                && hub
                    .device_kind(device_id)
                    .is_some_and(|k| k.rules().wrist_limits)
                && !hub.wrist_passed(device_id, action.host, a.card_id, a.card_digest)
        });

        let action_id = action.proof.action_id.as_str();
        let now = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        st.out.retain(|_, o| o.is_open(now));
        st.status.retain(|_, (_, due)| *due > now);
        // Known: forwarded again as it is (the satellite says how it stands),
        // without spending a message token.
        if let Some(known) = st.out.get(action_id) {
            if known.device_id != device_id
                || known.off
                || known.host != action.host
                || known.kind != action.kind
            {
                return Err(ActRefusal::Malformed);
            }
            let picture = image_bytes > 0;
            let max_resends = if picture {
                ACT_MAX_PICTURE_RESENDS
            } else {
                ACT_MAX_RESENDS
            };
            if known.resends >= max_resends {
                return Err(ActRefusal::RateLimited);
            }
            if picture {
                // A forwarded resend carries the pictures again, so it spends
                // their bytes. Past the allowance it is not forwarded: the
                // device is told how the action stands if the host has said,
                // else it is refused (closed, `rate_limited`).
                let known_last = known.last;
                let limits = st
                    .limits
                    .entry(device_id.to_string())
                    .or_insert_with(|| DeviceLimits::new(now));
                if !limits.take_image_bytes(image_bytes, now) {
                    drop(st);
                    let Some(state) = known_last else {
                        return Err(ActRefusal::RateLimited);
                    };
                    let now_ms = self.clock.wall_ms();
                    hub.send_to_device(
                        device_id,
                        ServerMsg::DeviceActResult {
                            action_id: action_id.to_string(),
                            host: action.host.to_string(),
                            state,
                            reason: None,
                            at_ms: now_ms,
                            server_time_ms: now_ms,
                            by: None,
                            choice: None,
                            revision: None,
                            run_id: None,
                            tag: None,
                        },
                    );
                    return Ok(());
                }
            }
            if let Some(known) = st.out.get_mut(action_id) {
                known.resends += 1;
            }
            drop(st);
            info!(%action_id, "a device action sent again: forwarded as it is");
            return self.forward(hub, device_id, action.host, msg);
        }
        fresh?;
        if wrist_refused {
            return Err(ActRefusal::DenyOnly);
        }
        st.limits.retain(|_, l| !l.is_idle(now));
        let limits = st
            .limits
            .entry(device_id.to_string())
            .or_insert_with(|| DeviceLimits::new(now));
        if !limits.take_send(action.kind, image_bytes, now) {
            return Err(ActRefusal::RateLimited);
        }
        st.out.insert(
            action_id.to_string(),
            ActOutstanding {
                device_id: device_id.to_string(),
                host: action.host.to_string(),
                kind: action.kind,
                expires: now + ACT_OUTSTANDING_TTL,
                last: None,
                resends: 0,
                off: false,
            },
        );
        drop(st);
        let forwarded = self.forward(hub, device_id, action.host, msg);
        if forwarded.is_err() {
            self.state.lock().unwrap().out.remove(action_id);
        }
        forwarded
    }

    fn forward(
        &self,
        hub: &dyn ActHub,
        device_id: &str,
        host: &str,
        msg: &ClientMsg,
    ) -> Result<(), ActRefusal> {
        hub.router()
            .send_act_with_build(
                host,
                new_request_id(),
                device_id,
                msg.clone(),
                hub.client_build(device_id),
            )
            .map_err(|why| match why {
                HostUnavailableReason::EgressMetadata => ActRefusal::EgressMetadata,
                _ => ActRefusal::HostUnreachable,
            })
    }

    fn refuse(&self, hub: &dyn ActHub, device_id: &str, action: &Action<'_>, reason: ActRefusal) {
        let action_id = action.proof.action_id.clone();
        let now_ms = self.clock.wall_ms();
        warn!(%action_id, host = action.host, reason = reason.as_str(), "a device action was refused on the primary");
        hub.send_to_device(
            device_id,
            ServerMsg::DeviceActResult {
                action_id: action_id.clone(),
                host: action.host.to_string(),
                state: ActState::Refused,
                reason: Some(reason),
                at_ms: now_ms,
                server_time_ms: now_ms,
                by: None,
                choice: None,
                revision: None,
                run_id: None,
                tag: None,
            },
        );
        // Every refusal is counted in the log, and a flood (a copied token
        // signing nothing) cannot evict other lines: past the rate, refusals
        // are counted and the next logged line carries how many (`suppressed`).
        // The echo to the host follows the same rate.
        let now = self.clock.mono();
        let (allowed, suppressed) = {
            let mut st = self.state.lock().unwrap();
            let allowed = st
                .audits
                .entry(device_id.to_string())
                .or_insert_with(|| {
                    Bucket::new(1.0, 20.0, Duration::from_secs(u32::MAX as u64), now)
                })
                .take(now)
                == Verdict::Allow;
            let count = st.suppressed.entry(device_id.to_string()).or_default();
            if allowed {
                (true, std::mem::take(count))
            } else {
                *count = count.saturating_add(1);
                (false, 0)
            }
        };
        if !allowed {
            return;
        }
        self.log.append(&ActivityEntry {
            ts: self.clock.now_utc(),
            device_id: device_id.to_string(),
            device_name: hub.device_name(device_id).unwrap_or_default(),
            host: bounded(action.host),
            tag: bounded(action.tag),
            focus_label: None,
            kind: ActivityKind::RefusedAction,
            action_id: bounded(&action_id),
            result: Some(ActState::Refused),
            reason: Some(reason),
            suppressed,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: action
                .session
                .filter(|c| super::session::is_agent_name(c.agent))
                .map(|c| c.agent.to_string()),
        });
        // The host it named hears it too, if it is a connected personal one.
        if hub.router().host_egress(action.host) == Some(Egress::Personal) {
            hub.router().send_server_to_host_if_personal(
                action.host,
                ServerMsg::DeviceActAudit {
                    device_id: device_id.to_string(),
                    tag: bounded(action.tag),
                    kind: action.kind,
                    action_id: bounded(&action_id),
                    reason,
                    at_ms: now_ms,
                },
            );
        }
    }

    /// A device asks where its own actions on `host` stand: forwarded to the
    /// host (which answers only for that device's ids), at most 20 ids.
    fn status(
        &self,
        hub: &dyn ActHub,
        device_id: &str,
        host: &str,
        action_ids: &[String],
        msg: &ClientMsg,
    ) {
        let Some(key) = hub.act_key(device_id) else {
            return;
        };
        // A read of the decides the primary ran itself is the executor's own
        // record of them (it counts and limits status reads as a satellite does).
        if let Some(local) = self.local.get().filter(|l| l.host == host) {
            return self.run_local_frame(hub, local, device_id, key, msg);
        }
        // A status read is a read of a personal host's records: a work host
        // is never asked, and a host that is not connected cannot answer.
        let unavailable = match hub.router().host_egress(host) {
            None => Some(HostUnavailableReason::NotConnected),
            Some(Egress::Work) => Some(HostUnavailableReason::EgressMetadata),
            Some(Egress::Personal) => None,
        };
        if let Some(reason) = unavailable {
            hub.send_to_device(
                device_id,
                ServerMsg::HostUnavailable {
                    host: bounded(host),
                    reason,
                },
            );
            return;
        }
        let now = self.clock.mono();
        let ids: Vec<String> = action_ids
            .iter()
            .filter(|id| proof::is_action_id(id))
            .take(ACT_MAX_STATUS_IDS)
            .cloned()
            .collect();
        {
            let mut st = self.state.lock().unwrap();
            let limits = st
                .limits
                .entry(device_id.to_string())
                .or_insert_with(|| DeviceLimits::new(now));
            if !limits.take_status(now) {
                return;
            }
            st.status.retain(|_, (_, due)| *due > now);
            for id in &ids {
                st.status.insert(
                    (host.to_string(), id.clone()),
                    (device_id.to_string(), now + STATUS_TTL),
                );
            }
        }
        let forwarded = ClientMsg::DeviceActStatus {
            host: host.to_string(),
            action_ids: ids,
        };
        let _ = msg;
        if let Err(reason) = hub
            .router()
            .send_act(host, new_request_id(), device_id, forwarded)
        {
            hub.send_to_device(
                device_id,
                ServerMsg::HostUnavailable {
                    host: host.to_string(),
                    reason,
                },
            );
        }
    }

    /// A satellite's `act_reply`. Delivered to every live connection of the
    /// device only when it is a `DeviceActResult` for an action outstanding
    /// (or asked about) for **that** host, naming the record's own host, and from a
    /// work record only when it is for an outstanding `decide` or auto-mode off;
    /// otherwise dropped
    /// and counted.
    pub fn accept_act_reply(
        &self,
        hub: &dyn ActHub,
        record: &SatelliteRecord,
        msg: ServerMsg,
    ) -> Result<(), ActReplyDrop> {
        let result = self.judge_reply(record, msg);
        match result {
            Ok((device_id, msg)) => {
                hub.send_to_device(&device_id, msg);
                Ok(())
            }
            Err(why) => {
                self.drops.count(why);
                Err(why)
            }
        }
    }

    fn judge_reply(
        &self,
        record: &SatelliteRecord,
        msg: ServerMsg,
    ) -> Result<(String, ServerMsg), ActReplyDrop> {
        // A work host's reply counts only as a decide's or an off's result, below.
        let work = record.egress != Egress::Personal;
        if work && !matches!(msg, ServerMsg::DeviceActResult { .. }) {
            return Err(ActReplyDrop::WorkHost);
        }
        let ServerMsg::DeviceActResult {
            action_id,
            host,
            state,
            reason,
            at_ms,
            by,
            choice,
            run_id,
            tag,
            ..
        } = msg
        else {
            return Err(ActReplyDrop::WrongVariant);
        };
        if host != record.name {
            return Err(ActReplyDrop::WrongHostField);
        }
        let now = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        st.out.retain(|_, o| o.is_open(now));
        st.status.retain(|_, (_, due)| *due > now);
        let device_id = match st.out.get_mut(&action_id) {
            Some(o)
                if o.host == record.name
                    && state != ActState::Unknown
                    && (!work || o.kind == ActKind::Decide || o.off) =>
            {
                // Not forwarded again after its last word: kept 10 minutes to
                // answer a re-send.
                o.last = Some(state);
                if state.is_terminal() {
                    o.expires = now + ACT_DEDUPE_TTL;
                }
                o.device_id.clone()
            }
            // A work host is never asked where an action stands, and its word
            // on anything but an outstanding decide or off is dropped.
            _ if work => return Err(ActReplyDrop::WorkHost),
            found => {
                // Another host's id; an `unknown` from the right host for an
                // id nobody asked about is just unknown.
                let foreign = found.is_some_and(|o| o.host != record.name);
                match st.status.remove(&(record.name.clone(), action_id.clone())) {
                    Some((device_id, _)) => device_id,
                    None if foreign => return Err(ActReplyDrop::ForeignHost),
                    None => return Err(ActReplyDrop::Unknown),
                }
            }
        };
        drop(st);
        Ok((
            device_id,
            ServerMsg::DeviceActResult {
                action_id,
                host,
                state,
                reason,
                at_ms,
                server_time_ms: self.clock.wall_ms(),
                // Who answered and what: only with an answer's states, bounded
                // and redacted again here (the primary trusts no satellite's text).
                by: by
                    .filter(|_| is_answer_state(state))
                    .map(|b| chat_safe::redacted_name(b, QUESTION_TEXT_CAP, &record.name)),
                choice: choice
                    .filter(|_| is_answer_state(state))
                    .map(|c| chat_safe::redacted_name(c, QUESTION_TEXT_CAP, &record.name)),
                revision: None,
                // A run's id only with a start's states, and only in its own form.
                run_id: run_id.filter(|id| {
                    matches!(state, ActState::RunStarted | ActState::RunInProgress)
                        && crate::data::perri_decisions::valid_id(id)
                }),
                // A session's tag only with its own state, and only as a tag.
                tag: tag.filter(|t| {
                    state == ActState::SessionStarted && super::session::is_session_tag(t)
                }),
            },
        ))
    }
}

fn is_answer_state(state: ActState) -> bool {
    matches!(state, ActState::Answered | ActState::AnsweredElsewhere)
}

/// A device-supplied field as it goes into a log line or an audit: at most
/// 128 characters, no control characters.
fn bounded(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(128).collect()
}

/// A refused signed answer to an approval or a decision stays refused.
fn is_final_on_refusal(kind: ActKind) -> bool {
    matches!(
        kind,
        ActKind::Approve
            | ActKind::Decide
            | ActKind::PerriQueue
            | ActKind::PerriStart
            | ActKind::PerriDecide
            | ActKind::PerriAuto
            | ActKind::SessionCreate
    )
}

#[cfg(test)]
mod refused_cap_tests {
    use super::*;
    use crate::ipc::act::rules::ApproveBody;
    use crate::ipc::act::ActProof;
    use crate::ipc::protocol::DeviceApproveAnswer;

    fn router() -> (ActRouter, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
        (ActRouter::new(Arc::new(ActClock::default()), log), dir)
    }

    fn proof(n: usize) -> ActProof {
        ActProof {
            action_id: format!("{n:08x}-1111-4111-8111-111111111111"),
            created_at_ms: 0,
            sig: String::new(),
        }
    }

    fn action(proof: &ActProof) -> Action<'_> {
        Action {
            kind: ActKind::Approve,
            host: "h",
            tag: "t",
            text: None,
            turn_id: None,
            answer: None,
            approve: Some(ApproveBody {
                card_id: "c",
                card_digest: "d",
                nonce: "n",
                answer: DeviceApproveAnswer::AllowOnce,
            }),
            decide: None,
            perri_queue: None,
            perri_decide: None,
            perri_auto: None,
            session: None,
            images: &[],
            checked: None,
            proof,
        }
    }

    #[test]
    fn one_device_flooding_refusals_cannot_evict_another_devices_remembered_refusal() {
        let (r, _dir) = router();
        let victim = proof(0);
        r.remember_refused_approve("victim", &action(&victim), ActRefusal::ApprovalsOff);
        // Far more than the cap, all from one device.
        for n in 1..=(MAX_REFUSED_APPROVES_PER_DEVICE * 3) {
            let p = proof(n);
            r.remember_refused_approve("flooder", &action(&p), ActRefusal::ApprovalsOff);
        }
        assert_eq!(
            r.refused_approve("victim", &action(&victim)),
            Some(ActRefusal::ApprovalsOff),
            "the other device's entry is still there"
        );
        let own = r
            .state
            .lock()
            .unwrap()
            .refused_approves
            .keys()
            .filter(|(d, _)| d == "flooder")
            .count();
        assert_eq!(
            own, MAX_REFUSED_APPROVES_PER_DEVICE,
            "the flooder is held to its own cap"
        );
        // Its oldest entries were the ones pushed out.
        assert_eq!(r.refused_approve("flooder", &action(&proof(1))), None);
        let newest = proof(MAX_REFUSED_APPROVES_PER_DEVICE * 3);
        assert!(r.refused_approve("flooder", &action(&newest)).is_some());
    }

    /// What the router keeps of a forwarded action is ids and state, never the
    /// message: every field by name (a field added here, a copy of the frame,
    /// its text or its pictures, fails to compile this test until it is looked
    /// at), and the whole no bigger than those fields.
    #[test]
    fn an_outstanding_action_holds_ids_and_state_never_a_message() {
        let o = ActOutstanding {
            device_id: "d".into(),
            host: "h".into(),
            kind: ActKind::Send,
            expires: Instant::now(),
            last: None,
            resends: 0,
            off: false,
        };
        let ActOutstanding {
            device_id,
            host,
            kind,
            expires: _,
            last,
            resends,
            off,
        } = o;
        assert_eq!((device_id.as_str(), host.as_str()), ("d", "h"));
        assert_eq!((kind, last, resends, off), (ActKind::Send, None, 0, false));
        assert!(
            std::mem::size_of::<ActOutstanding>()
                <= 2 * std::mem::size_of::<String>()
                    + std::mem::size_of::<Instant>()
                    + std::mem::size_of::<u32>()
                    + 8,
            "{} bytes",
            std::mem::size_of::<ActOutstanding>()
        );
    }

    /// The router never forwards anything but a decide to a work host, so an
    /// outstanding action of another kind for one cannot arise; but the reply
    /// judge holds that line itself, whatever the table says.
    #[test]
    fn a_work_hosts_result_counts_only_for_an_outstanding_decide() {
        let (r, _dir) = router();
        let open = |kind, id: &str| {
            r.state.lock().unwrap().out.insert(
                id.to_string(),
                ActOutstanding {
                    device_id: "d".into(),
                    host: "w".into(),
                    kind,
                    expires: r.clock.mono() + std::time::Duration::from_secs(60),
                    last: None,
                    resends: 0,
                    off: false,
                },
            );
        };
        let result = |id: &str| ServerMsg::DeviceActResult {
            action_id: id.into(),
            host: "w".into(),
            state: ActState::Delivered,
            reason: None,
            at_ms: 1,
            server_time_ms: 2,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        };
        let work = SatelliteRecord {
            name: "w".into(),
            egress: Egress::Work,
        };
        let personal = SatelliteRecord {
            name: "w".into(),
            egress: Egress::Personal,
        };
        open(ActKind::Send, "send-1");
        open(ActKind::Decide, "decide-1");
        assert_eq!(
            r.judge_reply(&work, result("send-1")).unwrap_err(),
            ActReplyDrop::WorkHost
        );
        assert!(r.judge_reply(&personal, result("send-1")).is_ok());
        assert!(r.judge_reply(&work, result("decide-1")).is_ok());
    }

    /// A send with pictures is never remembered as a refused approve, whatever
    /// it was refused for.
    #[test]
    fn a_refused_picture_send_leaves_the_refused_approve_store_empty() {
        use crate::ipc::act::images::{DeviceActImage, ImageMediaType, ImageSource};
        let (r, _dir) = router();
        let images = vec![DeviceActImage {
            media_type: ImageMediaType::Png,
            source: ImageSource::Photo,
            data: "iVBORw0KGgo=".into(),
        }];
        let p = proof(1);
        let send = Action {
            kind: ActKind::Send,
            host: "h",
            tag: "t",
            text: Some("look"),
            turn_id: None,
            answer: None,
            approve: None,
            decide: None,
            perri_queue: None,
            perri_decide: None,
            perri_auto: None,
            session: None,
            images: &images,
            checked: None,
            proof: &p,
        };
        for reason in [
            ActRefusal::TooManyImages,
            ActRefusal::ImageTooLarge,
            ActRefusal::ImageUnreadable,
            ActRefusal::RateLimited,
        ] {
            r.remember_refused_approve("d", &send, reason);
        }
        assert!(r.state.lock().unwrap().refused_approves.is_empty());
        assert_eq!(r.outstanding(), 0);
    }
}
