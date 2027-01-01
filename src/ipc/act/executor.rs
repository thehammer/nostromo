//! A satellite runs one device action the primary forwarded (an uplink `act`
//! frame). The satellite has the last word: every check is made again here,
//! against this Mac's own acceptance record, its own pinned key and its own
//! clock, whatever the primary decided.
//!
//! In order, each refusal answered to the device (`act_reply`) and logged:
//! 1. this satellite is `personal` (a `work` one drops the frame and counts it);
//! 2. the verb is a send, a stop or a status read, with a well-formed action id,
//!    and a send's pictures pass the one image check (`too_many_images`,
//!    `malformed`, `image_too_large`, `image_unreadable`);
//! 3. the device is accepted here (`not_accepted`, or `revoked` when the
//!    roster in force no longer lists it);
//! 4. the signature, over this satellite's **own** host name, against the
//!    pinned key (`bad_proof`): an action signed for another host fails. A
//!    send with pictures is signed as `send_images`, over the digests this
//!    satellite computed from the bytes it decoded;
//! 5. an action id already seen answers its recorded state and does nothing;
//! 6. freshness on this machine's clock (`expired`, `clock_skew`);
//! 7. this device's rate limits, and its picture-byte allowance (`rate_limited`);
//! 8. the focus is open to devices and its per-focus switch is on
//!    (`focus_closed`), and the text rules. For an **approve** the one
//!    `device_approval_gate` instead (`approvals_off`, `not_accepted`,
//!    `focus_closed`): the same function that decides whether a card is shown;
//! 9. a durable `received` record, fsynced, **before** the session or the
//!    broker is touched;
//! 10. the send (its checked pictures handed to the target, which stages each
//!     as a file for the session), the stop, or the answer to a question (a held `AskUserQuestion`
//!     through the broker's questions-only method, else a card's option sent as
//!     a labelled device message), or the approve: the broker's
//!     `answer_from_device`, which decides the rest atomically under its lock
//!     (`answered_elsewhere`, `timed_out`, `not_pending`, `request_changed`,
//!     `deny_only`, or the one answer). This module never calls
//!     `ApprovalBroker::answer` and builds no `DecisionKind`: that stays true,
//!     because the broker method is the only device path to an allow besides
//!     `answer_questions_from_device`, and it builds the decision inside the
//!     broker from a two-value answer (`allow_once` or `deny`), never a kind,
//!     a rule or a note.
//!
//! A **session_create** (`docs/new-session-from-devices.md`) names no focus:
//! after step 5 come the switch (`sessions_off`), its own limit (3 a minute,
//! 20 an hour per device) and the choices, checked against a freshly built
//! list (`choices_changed`). Only iPhones and iPads (`kind_not_allowed`), and
//! every refusal of a signed one is final. The session is started after `run`
//! has returned.
//!
//! A `received` record with no later state, found when the daemon starts, is
//! `lost`: reported so, and never acted on again.
//!
//! Nothing here logs or records message text. Refusals and status reads are
//! written to the log a few per window per device and counted past that, and
//! every field a peer supplied is bounded first (see `activity_log`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::data::perri_curation::handle::{Applied, QueueOp, QueueOpError};
use crate::data::perri_curation::SetBy;

use super::acceptances::Standing;
use super::activity_log::{is_outcome_reason, ActivityLog, GateClass, RefusalGate};
use super::clock::ActClock;
use super::decide::{DecisionsGate, DeviceDecide, DeviceDecideResult};
use super::images::{self, CheckedImage};
use super::perri::{PerriGate, PerriStartResult};
use super::perri_queue::{actor_label, closed_op, queue_op, refusal_of, validate_content};
use super::proof::{self, PublicKey};
use super::rules::{check_fresh_for, check_text, Action, DeviceLimits, SessionStarts};
use super::session::{is_agent_name, SessionChoice, SessionDone, SessionPlan};
use super::{
    loggable, ActKind, ActRefusal, ActState, ActivityEntry, ActivityKind, ACT_DEDUPE_TTL,
    ACT_MAX_STATUS_IDS, LOG_ACTION_ID_MAX, LOG_DEVICE_ID_MAX, LOG_TAG_MAX,
};
use crate::approvals::broker::{
    DeviceAnswerResult, DeviceApprove, DeviceApproveResult, DeviceDecision,
};
use crate::approvals::device::ApprovalsGate;
use crate::approvals::wire::QuestionAnswer;
use crate::data::perri_decisions::{Answer, DeviceAnswer, DeviceAnswerResult as PerriAnswerResult};
use crate::ipc::chat_safe::{self, QUESTION_TEXT_CAP};
use crate::ipc::client_build::ClientBuild;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{
    ClientMsg, DeviceApproveAnswer, DeviceDecisionAnswer, NewSessionGate, ServerMsg,
};
use crate::ipc::session_manager::{DeviceOutcome, DeviceSender, OutcomeHook};
use crate::perri_auto::AutoOp;

/// What a Stop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopResult {
    Stopped,
    NotRunning,
}

/// A held request the device's answer names (any tool: the broker decides).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldQuestion {
    /// The one question's text and option labels, when the held request is an
    /// answerable `AskUserQuestion`; `None` for any other held request.
    pub question: Option<(String, Vec<String>)>,
}

/// A question card in the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardView {
    pub options: Vec<String>,
    pub multi_select: bool,
    /// The card's own tool-use id, when it is a tool call.
    pub tool_use_id: Option<String>,
    /// The first user turn after the card's turn, if there is one.
    pub later: Option<LaterTurn>,
}

/// A user turn that came after a question card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaterTurn {
    /// The device that sent it; `None`: typed on this Mac.
    pub device: Option<String>,
    pub text: String,
}

/// What the executor needs from the daemon it runs in. The production one is
/// the uplink's (acceptances, the forwarder's focus rules, the session
/// manager); tests give their own.
pub trait ActTarget: Send + Sync {
    /// Where `device_id` stands in this Mac's acceptance store.
    fn standing(&self, device_id: &str) -> Standing;
    /// The name this Mac knows a device by, for the log.
    fn device_name(&self, device_id: &str) -> Option<String>;
    /// The key of a device this Mac knows but does not (now) accept, so a
    /// refused frame is remembered only if that key signed it.
    fn known_key(&self, device_id: &str) -> Option<PublicKey> {
        let _ = device_id;
        None
    }
    /// May a device act on focus `tag`? Not for an unknown, sensitive or
    /// PHI-scoped focus, nor on a host that shares no transcripts.
    fn focus_open(&self, tag: &str) -> bool;
    /// Has the Mac left device messages on for `tag` (the per-focus switch)?
    fn device_gate(&self, tag: &str) -> bool;
    /// The held request with `tool_use_id`, if any.
    fn held_question(&self, tag: &str, tool_use_id: &str) -> Option<HeldQuestion>;
    /// The broker's questions-only answer (`answer_questions_from_device`).
    fn answer_held(
        &self,
        tag: &str,
        tool_use_id: &str,
        answers: Vec<QuestionAnswer>,
        device_name: &str,
    ) -> DeviceAnswerResult;
    /// The `AskQuestion` block `block_index` of turn `turn_id`, if it is one.
    fn card(&self, tag: &str, turn_id: &str, block_index: u32) -> Option<CardView>;
    /// The focus's label, redacted and at most 80 characters.
    fn focus_label(&self, tag: &str) -> Option<String>;
    /// Where `tag`'s tool-permission prompts stand for `device_id` (the one
    /// `device_approval_gate`, shared with card emission).
    fn approval_gate(&self, tag: &str, device_id: &str) -> ApprovalsGate {
        let _ = (tag, device_id);
        ApprovalsGate::FocusClosed
    }
    /// The broker's decision on a device's signed Allow once / Deny
    /// (`ApprovalBroker::answer_from_device`).
    fn approve(&self, req: &DeviceApprove<'_>) -> DeviceApproveResult {
        let _ = req;
        DeviceApproveResult::NotPending
    }
    /// When (wall-clock ms) card `card_id` was last offered to `device_id`'s
    /// attach on `tag` while the gate was open: the moment from which a
    /// signature counts. `None`: never offered to a live attach, so nothing
    /// the device signed can be for it. A test target that models no attach
    /// keeps the default, which holds a signature to nothing.
    fn offered_since(&self, tag: &str, device_id: &str, card_id: &str) -> Option<u64> {
        let _ = (tag, device_id, card_id);
        Some(0)
    }
    /// Record a refused approve in the approvals audit (closed facts only).
    fn audit_refusal(&self, tag: &str, card_id: &str, device_id: &str, reason: ActRefusal) {
        let _ = (tag, card_id, device_id, reason);
    }
    /// Where `tag`'s open decisions stand for `device_id` (the one
    /// `decision_gate`, shared with the facts stamped on the decision).
    fn decision_gate(&self, tag: &str, device_id: &str) -> DecisionsGate {
        let _ = (tag, device_id);
        DecisionsGate::FocusClosed
    }
    /// The registry's decision on a device's signed answer
    /// (`DecisionRegistry::answer_from_device`).
    /// `device_id` is the device answering: it is still accepted when the
    /// answer applies, judged again under the registry's lock.
    fn decide(&self, req: &DeviceDecide<'_>, device_id: &str) -> DeviceDecideResult {
        let _ = (req, device_id);
        DeviceDecideResult::NotPending
    }
    /// Does this daemon keep the Perri queue's manual states (the primary)?
    /// Only then does it run a `perri_queue`; any other refuses it
    /// `host_unreachable`.
    fn perri_queue_here(&self) -> bool {
        false
    }
    /// Apply a device's change to the Perri queue, recorded as `actor`'s. The
    /// op's content was judged by `perri_curation::validate` already; the
    /// store judges it again as it applies it.
    fn perri_queue(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        let _ = (op, actor);
        Err(QueueOpError::NotOnThisMac)
    }
    /// Where `device_id` stands with this Mac's Perri (the one
    /// `device_perri_gate`, shared with the projection and the review read).
    fn perri_gate(&self, device_id: &str) -> PerriGate {
        let _ = device_id;
        PerriGate::Unavailable
    }
    /// Start Perri's review as `device_name`'s (`PerriRunner::start_detached`).
    fn perri_start(&self, device_name: &str) -> PerriStartResult {
        let _ = device_name;
        PerriStartResult::Unavailable
    }
    /// The decision store's verdict on a device's signed answer
    /// (`Engine::answer_from_device`), and the post when it won.
    fn perri_decide(&self, req: &DeviceAnswer<'_>) -> PerriAnswerResult {
        let _ = req;
        PerriAnswerResult::NotOpen
    }
    /// A Device activity label for decision `decision_id` (`"<repo> #<n>"` or
    /// `"<k> <batch words>"`), if it is known here.
    fn perri_focus_label(&self, decision_id: &str) -> Option<String> {
        let _ = decision_id;
        None
    }
    /// Turn Perri's auto mode on, or keep it on, as `device_name`'s. The gate
    /// and the signature were checked; the rest is the permission's own.
    fn perri_auto_arm(
        &self,
        op: AutoOp,
        scope_digest: &str,
        device_name: &str,
    ) -> Result<(), ActRefusal> {
        let _ = (op, scope_digest, device_name);
        Err(ActRefusal::AutoUnavailable)
    }
    /// Turn it off as `device_name`'s: `true` when it was on (or had turned
    /// itself off), `false` when it was off already.
    fn perri_auto_off(&self, device_name: &str) -> Result<bool, ActRefusal> {
        let _ = device_name;
        Err(ActRefusal::AutoUnavailable)
    }
    /// Where `device_id` stands with this Mac's "New sessions from devices".
    fn sessions_gate(&self, _device_id: &str) -> NewSessionGate {
        NewSessionGate::SwitchedOff
    }

    /// Check a device's choices against what is on offer now, reading only.
    fn plan_session(&self, _choice: &SessionChoice<'_>) -> Result<SessionPlan, ActRefusal> {
        Err(ActRefusal::ChoicesChanged)
    }

    /// Start a planned session and tell `done` how it ended. It must not hold
    /// the caller up: slow work goes elsewhere. A failure leaves nothing.
    fn start_session(&self, _plan: SessionPlan, done: SessionDone) {
        done.finish(Err(ActRefusal::StartFailed));
    }

    /// Queue or write `text` to `tag`'s session as `sender`'s.
    ///
    /// `images` are the checked pictures of a send (empty for a text-only
    /// one, and for a card's option sent as text): the target stages each as a
    /// file for the session to read and deletes it if the send fails.
    fn send(
        &self,
        tag: &str,
        text: &str,
        images: &[CheckedImage],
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

/// The most unsigned offs whose results are kept for a resend.
const MAX_OFFS_REMEMBERED: usize = 256;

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
    /// For an answer: who answered and what.
    by: Option<String>,
    choice: Option<String>,
    /// For an approve: what this device itself answered.
    own: Option<DeviceApproveAnswer>,
    /// For a send: how many pictures and their decoded bytes (never content).
    images: (u32, u64),
    /// For a `perri_queue`: which change (a closed word), and the queue's
    /// revision after it.
    op: Option<&'static str>,
    revision: Option<u64>,
    /// For a Perri verb: the line kind of its non-refused lines (which answer
    /// a decide gave), the decision's label, and the run a start named.
    perri: Option<PerriFacts>,
    /// For a `session_create`: the agent asked for.
    agent: Option<String>,
}

impl Seen {
    /// The remembered result of an auto-mode off (an arm's choice is never that).
    fn is_auto_off(&self) -> bool {
        self.kind == ActKind::PerriAuto && self.choice.as_deref() == Some("off")
    }
}

/// What a Perri verb's lines and answers carry beyond the common fields.
#[derive(Debug, Clone, Default)]
struct PerriFacts {
    line: Option<ActivityKind>,
    focus: Option<String>,
    run_id: Option<String>,
}

#[derive(Default)]
struct ExecState {
    /// By (device id, action id): the last state of every action seen in the
    /// last 10 minutes (reloaded from the log when the daemon starts).
    seen: HashMap<(String, String), Seen>,
    limits: HashMap<String, DeviceLimits>,
    /// The card answers sent as messages, by (tag, turn id, block index): the
    /// (device id, action id) of the answer, whose own record says how it
    /// stands. A second answer to the same card is told that state. Pruned with
    /// the `seen` record it points at, so never while that has no last word.
    answered_cards: HashMap<(String, String, u32), (String, String)>,
    /// Each device's session starts, limited on their own.
    session_starts: HashMap<String, SessionStarts>,
    /// Which refusal and status lines are written: a flood is counted.
    gate: RefusalGate,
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
    /// `act` frames dropped because this satellite is a `work` one and they
    /// were not a decide.
    work_drops: AtomicU64,
    /// The build the primary named for the device whose frame is being run
    /// (set and cleared inside `run_with_build`, under `run_lock`).
    run_build: Mutex<Option<ClientBuild>>,
    /// For what finishes after `run` has returned (a session's start).
    me: Weak<ActExecutor>,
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
        let exec = Arc::new_cyclic(|me| Self {
            me: me.clone(),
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
            run_build: Mutex::new(None),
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
        // Weak: the executor owns the sender this task listens on, so a strong
        // handle would keep the executor (and the session manager behind its
        // target) alive for as long as the runtime lives.
        let exec = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some((device_id, action_id, outcome)) = rx.recv().await {
                let Some(exec) = exec.upgrade() else { break };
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
                    by: None,
                    choice: None,
                    own: own_of(e.kind),
                    images: (e.image_count, e.image_bytes),
                    op: e.op.as_deref().and_then(closed_op),
                    revision: None,
                    perri: perri_facts_of(e.kind, e.focus_label.as_deref()),
                    agent: e.agent.clone(),
                });
            } else if state == ActState::Refused
                && matches!(
                    e.kind,
                    ActivityKind::ApprovedRequest
                        | ActivityKind::DeniedRequest
                        | ActivityKind::AnsweredDecision
                        | ActivityKind::ChangedReviewQueue
                        | ActivityKind::StartedReview
                        | ActivityKind::ApprovedPr
                        | ActivityKind::RequestedChanges
                        | ActivityKind::LeftReview
                        | ActivityKind::AutoModeOn
                        | ActivityKind::AutoModeReconfirmed
                        | ActivityKind::StartedSession
                )
                && !st.seen.contains_key(&key)
            {
                // An approve or a decide refused before it was ever received: its
                // last word (a received one has its own `received` line above).
                st.seen.insert(
                    key,
                    Seen {
                        state,
                        reason: e.reason,
                        at_ms,
                        changed: mono,
                        kind: kind_of(e.kind).unwrap_or(ActKind::Approve),
                        tag: e.tag.clone(),
                        device_name: e.device_name.clone(),
                        by: None,
                        choice: None,
                        own: own_of(e.kind),
                        images: (0, 0),
                        op: e.op.as_deref().and_then(closed_op),
                        revision: None,
                        perri: perri_facts_of(e.kind, e.focus_label.as_deref()),
                        agent: e.agent.clone(),
                    },
                );
            } else if let Some(seen) = st.seen.get_mut(&key) {
                if !seen.state.is_terminal() {
                    if state == ActState::SessionStarted {
                        seen.tag = e.tag.clone();
                    }
                    seen.state = state;
                    // A `lost` line written before the reason existed has none.
                    seen.reason = match state {
                        ActState::Lost => Some(ActRefusal::MayHaveReached),
                        _ => e.reason,
                    };
                    seen.at_ms = at_ms;
                }
            }
        }
        // Received (or queued) before the daemon stopped, and never more: lost.
        let mut lost = Vec::new();
        for ((device_id, action_id), seen) in st.seen.iter_mut() {
            if !seen.state.is_terminal() {
                // The text may have gone in before the daemon stopped.
                seen.state = ActState::Lost;
                seen.reason = Some(ActRefusal::MayHaveReached);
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
                match (seen.own, seen.perri.as_ref().and_then(|p| p.line)) {
                    (Some(own), _) => approve_activity_kind(own, ActState::Lost),
                    (None, Some(line)) => line,
                    (None, None) => activity_kind(seen.kind, ActState::Lost),
                },
                &action_id,
                ActState::Lost,
                Some(ActRefusal::MayHaveReached),
                (seen.images, seen.op),
                seen.perri.as_ref().and_then(|p| p.focus.clone()),
                seen.agent.clone(),
            );
        }
    }

    /// Run one `act` frame from the primary, for `device_id`.
    pub fn run(&self, device_id: &str, msg: &ClientMsg) {
        self.run_with_build(device_id, msg, None)
    }

    /// [`Self::run`] with the build the primary says the device reported. It
    /// is information for the agent's note only: re-validated here, and never
    /// part of what is signed or checked.
    pub fn run_with_build(&self, device_id: &str, msg: &ClientMsg, build: Option<ClientBuild>) {
        // A panic in an earlier run (a session write) poisons nothing that matters here.
        let _one_at_a_time = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        *self.run_build.lock().unwrap_or_else(|e| e.into_inner()) =
            build.and_then(ClientBuild::validated);
        self.run_locked(device_id, msg);
        *self.run_build.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn current_build(&self) -> Option<ClientBuild> {
        self.run_build
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn run_locked(&self, device_id: &str, msg: &ClientMsg) {
        // 1. A work satellite takes a decision's answer (`device_act_decide`)
        // and the unsigned auto-mode off, which can only stop it posting, and
        // nothing else: any other act (a status read included) is dropped and
        // counted, as it always was.
        if let (false, ClientMsg::DeviceActSessionCreate { proof, .. }) =
            (self.egress == Egress::Personal, msg)
        {
            let id = Some(proof.action_id.as_str()).filter(|id| proof::is_action_id(id));
            return self.answer(
                id.unwrap_or_default(),
                ActState::Refused,
                Some(ActRefusal::EgressMetadata),
                self.clock.wall_ms(),
            );
        }
        if self.egress != Egress::Personal
            && !matches!(
                msg,
                ClientMsg::DeviceActDecide { .. } | ClientMsg::DevicePerriAutoOff { .. }
            )
        {
            self.work_drops.fetch_add(1, Ordering::Relaxed);
            warn!("a work satellite dropped a device action");
            return;
        }
        // A field too long to log is refused before anything else looks at it
        // or writes it down (the log never holds its content).
        if device_id.chars().count() > LOG_DEVICE_ID_MAX
            || device_id.chars().any(char::is_control)
            || Action::of(msg).is_some_and(|a| a.tag.chars().count() > LOG_TAG_MAX)
        {
            return self.refuse_unidentified(device_id, msg);
        }
        self.flush_suppressed();
        if let ClientMsg::DeviceActStatus { host, action_ids } = msg {
            return self.status(device_id, host, action_ids);
        }
        if let ClientMsg::DevicePerriAutoOff {
            host,
            action_id,
            device_name,
        } = msg
        {
            return self.auto_off(device_id, host, action_id, device_name.as_deref());
        }
        // 2. Only a send, a stop or an answer.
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
        // The Perri queue's states live on the primary: a satellite or a work
        // Mac never runs a change to them, whoever signed it.
        if action.kind == ActKind::PerriQueue && !self.target.perri_queue_here() {
            return refuse(ActRefusal::HostUnreachable);
        }
        // The pictures of a send are decoded and checked here, on this Mac's
        // own account: whatever the primary decided, nothing but the bytes
        // that pass this check is signed over, staged or sent.
        let checked = match images::check(action.images) {
            Ok(c) => c,
            Err(reason) => return refuse(reason),
        };
        let image_count = checked.len() as u32;
        let image_bytes: u64 = checked.iter().map(|i| i.bytes.len() as u64).sum();
        let action = action.with_checked(&checked);
        // An approve's or a decide's fields are shaped before anything else
        // looks at them (an answer that is not one is `malformed` before the
        // signature is looked at).
        if matches!(
            action.kind,
            ActKind::Approve
                | ActKind::Decide
                | ActKind::PerriQueue
                | ActKind::PerriStart
                | ActKind::PerriDecide
                | ActKind::PerriAuto
                | ActKind::SessionCreate
        ) {
            if let Err(reason) = action.check_shape() {
                return refuse(reason);
            }
        }
        // 3. Accepted on this Mac, by its own record.
        let (key, name, kind): (PublicKey, String, DeviceKind) =
            match self.target.standing(device_id) {
                Standing::Accepted { key, name, kind } => (key, name, kind),
                // An approve refused here is final too (acceptance removed, then
                // restored, must not let the same signed frame through), but only
                // when the frame's signature verifies for a device this Mac knows:
                // nobody can burn a device's action ids without its key.
                Standing::NotAccepted => {
                    let verified = self.signed_by_known_key(device_id, &action);
                    return self.refuse_approve(
                        device_id,
                        &name,
                        &action,
                        ActRefusal::NotAccepted,
                        verified,
                    );
                }
                Standing::Revoked => {
                    let verified = self.signed_by_known_key(device_id, &action);
                    return self.refuse_approve(
                        device_id,
                        &name,
                        &action,
                        ActRefusal::Revoked,
                        verified,
                    );
                }
            };
        let refuse = |reason: ActRefusal| {
            self.refuse(device_id, &name, &action, reason);
        };
        // A watch never answers a decision: its card cannot be shown whole.
        if action.kind == ActKind::Decide && kind.rules().wrist_limits {
            return self.refuse_approve(
                device_id,
                &name,
                &action,
                ActRefusal::NotAnswerable,
                false,
            );
        }
        // A watch has no screen to change the queue from, nor to read a review on.
        if matches!(
            action.kind,
            ActKind::PerriQueue | ActKind::PerriStart | ActKind::PerriDecide
        ) && kind.rules().wrist_limits
        {
            return self.refuse_approve(device_id, &name, &action, ActRefusal::NotAct, false);
        }
        // Nor any kind but an iPhone or iPad to give a standing permission from.
        if action.kind == ActKind::PerriAuto && !kind.rules().may_arm_standing_permission {
            return self.refuse_approve(
                device_id,
                &name,
                &action,
                ActRefusal::KindNotAllowed,
                false,
            );
        }
        // Nor any other kind to start a session from.
        if action.kind == ActKind::SessionCreate && !kind.rules().may_start_sessions {
            let verified = action.verify(&key, device_id, &self.host);
            return self.refuse_approve(
                device_id,
                &name,
                &action,
                ActRefusal::KindNotAllowed,
                verified,
            );
        }
        // 4. Signed by the pinned key, for this host.
        if !action.verify(&key, device_id, &self.host) {
            return refuse(ActRefusal::BadProof);
        }
        // Pictures come from an iPhone or iPad only. A device of any other
        // kind (a watch, once one can hold Act) is refused `not_act`.
        if !checked.is_empty() && !crate::ipc::act::images::kind_may_send_pictures(kind) {
            return refuse(ActRefusal::NotAct);
        }
        // 5. Seen before: say how it stands, do nothing.
        let key_seen = (device_id.to_string(), action_id.to_string());
        let now = self.clock.mono();
        {
            let mut st = self.state.lock().unwrap();
            // An action with no last word yet (queued behind a long turn) is
            // kept until it has one, however long that takes: its fate must
            // still reach the device and the log.
            st.seen.retain(|_, s| {
                !s.state.is_terminal() || now.saturating_duration_since(s.changed) < ACT_DEDUPE_TTL
            });
            let ExecState {
                seen,
                answered_cards,
                ..
            } = &mut *st;
            answered_cards.retain(|_, k| seen.contains_key(k));
            if let Some(seen) = st.seen.get(&key_seen) {
                let (state, reason, at_ms) = (seen.state, seen.reason, seen.at_ms);
                let revision = seen.revision.filter(|_| state == ActState::Answered);
                let run_id = seen.perri.as_ref().and_then(|p| p.run_id.clone());
                let tag = (state == ActState::SessionStarted).then(|| seen.tag.clone());
                // Who answered and what only with an answer's own states.
                let (by, choice) = match seen.state {
                    ActState::Answered | ActState::AnsweredElsewhere => {
                        (seen.by.clone(), seen.choice.clone())
                    }
                    _ => (None, None),
                };
                drop(st);
                info!(%action_id, ?state, "a device action seen before: answered, not run");
                return self.answer_with(
                    action_id,
                    state,
                    reason,
                    at_ms,
                    Extra {
                        by,
                        choice,
                        revision,
                        run_id,
                        tag,
                    },
                );
            }
        }
        // 6. Fresh by this machine's clock.
        if let Err(reason) = check_fresh_for(
            action.kind,
            action.proof.created_at_ms,
            self.clock.wall_ms(),
        ) {
            return self.refuse_approve(device_id, &name, &action, reason, true);
        }
        // 7. A session: the switch, then its own limit. Then this device's
        // limits on this Mac.
        if action.kind == ActKind::SessionCreate {
            if let Err(reason) = self.admit_session_start(device_id, now) {
                return self.refuse_approve(device_id, &name, &action, reason, true);
            }
        }
        {
            let mut st = self.state.lock().unwrap();
            st.limits.retain(|_, l| !l.is_idle(now));
            let limits = st
                .limits
                .entry(device_id.to_string())
                .or_insert_with(|| DeviceLimits::new(now));
            if !limits.take_send(action.kind, image_bytes, now) {
                drop(st);
                return self.refuse_approve(
                    device_id,
                    &name,
                    &action,
                    ActRefusal::RateLimited,
                    true,
                );
            }
        }
        // 8. The focus, then the text. An approve is judged by the one approvals
        // gate (the same function that decides whether a card is shown).
        let mut not_before_ms = 0;
        let mut plan = None;
        if let Some(c) = action.session {
            let choice = SessionChoice {
                agent: c.agent,
                project: c.project,
                model: c.model,
                effort: c.effort,
                label: c.label,
                device_name: &name,
            };
            match self.target.plan_session(&choice) {
                Ok(planned) => plan = Some(planned),
                Err(reason) => return self.refuse_approve(device_id, &name, &action, reason, true),
            }
        } else if action.kind == ActKind::Approve {
            let gate_refusal = match self.target.approval_gate(action.tag, device_id) {
                ApprovalsGate::Open => None,
                ApprovalsGate::SwitchedOff => Some(ActRefusal::ApprovalsOff),
                ApprovalsGate::NotAccepted => Some(ActRefusal::NotAccepted),
                _ => Some(ActRefusal::FocusClosed),
            };
            if let Some(reason) = gate_refusal {
                return self.refuse_approve(device_id, &name, &action, reason, true);
            }
            // An Allow counts only if it was signed after the gate last opened
            // for this device, and for a card that was offered to it. The first
            // is judged by the broker under its lock (`not_before_ms`), after
            // its own checks of the request, so a clock far behind is still
            // told so; a card never offered is refused here. A Deny is the safe
            // direction and is not held to either.
            if let Some(a) = action.approve {
                if a.answer == DeviceApproveAnswer::AllowOnce {
                    match self.target.offered_since(action.tag, device_id, a.card_id) {
                        Some(since) => not_before_ms = since,
                        None => {
                            return self.refuse_approve(
                                device_id,
                                &name,
                                &action,
                                ActRefusal::RequestChanged,
                                true,
                            )
                        }
                    }
                }
            }
        } else if action.kind == ActKind::Decide {
            let gate_refusal = match self.target.decision_gate(action.tag, device_id) {
                DecisionsGate::Open => None,
                DecisionsGate::SwitchedOff => Some(ActRefusal::DecisionsOff),
                DecisionsGate::NotAccepted => Some(ActRefusal::NotAccepted),
                DecisionsGate::FocusClosed => Some(ActRefusal::FocusClosed),
            };
            if let Some(reason) = gate_refusal {
                return self.refuse_approve(device_id, &name, &action, reason, true);
            }
        } else if matches!(
            action.kind,
            ActKind::PerriStart | ActKind::PerriDecide | ActKind::PerriAuto
        ) {
            // The one Perri gate: personal, the switch, Perri set up here, the
            // device accepted now (the projection's `gate` and the review read
            // ask the same function).
            if let Some(reason) = self.target.perri_gate(device_id).refusal() {
                return self.refuse_approve(device_id, &name, &action, reason, true);
            }
        } else if action.kind == ActKind::PerriQueue {
            // The bounds on what is written, by the daemon's own validator,
            // before anything is recorded.
            if let Some(Err(reason)) = action.perri_queue.as_ref().map(validate_content) {
                return self.refuse_approve(device_id, &name, &action, reason, true);
            }
        } else {
            if !self.target.focus_open(action.tag) || !self.target.device_gate(action.tag) {
                return refuse(ActRefusal::FocusClosed);
            }
            if let Err(reason) = action.check_shape() {
                return refuse(reason);
            }
        }
        // 9. Recorded, durably, before anything is done.
        let at_ms = self.clock.wall_ms();
        let perri = self.perri_facts(&action, true);
        // A session's lines name the tag it will have, not the signed word.
        let tag = plan
            .as_ref()
            .map_or(action.tag, |p| p.tag.as_str())
            .to_string();
        let agent = action.session.map(|c| c.agent.to_string());
        let mut entry = self.entry(
            device_id,
            &name,
            &tag,
            match (action.approve, perri.as_ref().and_then(|p| p.line)) {
                (Some(a), _) => approve_activity_kind(a.answer, ActState::Received),
                (None, Some(line)) => line,
                (None, None) => activity_kind(action.kind, ActState::Received),
            },
            action_id,
            Some(ActState::Received),
            None,
        );
        if let Some(p) = &perri {
            entry.focus_label = p.focus.clone();
        }
        entry.image_count = image_count;
        entry.image_bytes = image_bytes;
        let op = action.perri_queue.and_then(|q| q.op_word());
        entry.op = op.map(str::to_owned);
        entry.agent = agent.clone();
        if let Err(e) = self.log.append_durable(&entry) {
            warn!(%action_id, "a device action was refused: it could not be recorded: {e}");
            return self.refuse_approve(device_id, &name, &action, ActRefusal::SessionEnded, true);
        }
        self.state.lock().unwrap().seen.insert(
            key_seen,
            Seen {
                state: ActState::Received,
                reason: None,
                at_ms,
                changed: now,
                kind: action.kind,
                tag,
                device_name: name.clone(),
                by: None,
                choice: action.answer.map(|a| a.option_label.to_string()),
                own: action.approve.map(|a| a.answer),
                images: (image_count, image_bytes),
                op,
                revision: None,
                perri,
                agent,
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
                    client_build: self.current_build(),
                };
                let text = action.text.unwrap_or_default();
                if let Err(e) = self.target.send(action.tag, text, &checked, sender, hook) {
                    warn!(%action_id, "a device message could not be sent: {e:#}");
                    // A full picture directory is `rate_limited` (retry later);
                    // anything else is the session being gone.
                    let full = crate::ipc::act::image_staging::is_staging_full(&e);
                    self.settle(
                        device_id,
                        action_id,
                        ActState::Refused,
                        Some(if full {
                            ActRefusal::RateLimited
                        } else {
                            ActRefusal::SessionEnded
                        }),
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
            ActKind::Answer => self.do_answer(device_id, &name, kind, &action),
            ActKind::Approve => self.do_approve(device_id, &name, kind, &action, not_before_ms),
            ActKind::Decide => self.do_decide(device_id, &name, &action),
            ActKind::PerriQueue => self.do_perri_queue(device_id, &name, &action),
            ActKind::PerriStart => self.do_perri_start(device_id, &name, &action),
            ActKind::PerriDecide => self.do_perri_decide(device_id, &name, &action),
            ActKind::PerriAuto => self.do_perri_auto(device_id, &name, &action),
            ActKind::SessionCreate => {
                let Some(plan) = plan else { return };
                let me = self.me.clone();
                let (dev, act) = (device_id.to_string(), action_id.to_string());
                let done = SessionDone::new(move |result| {
                    if let Some(exec) = me.upgrade() {
                        exec.session_ended(&dev, &act, result);
                    }
                });
                let me = self.me.clone();
                let dev = device_id.to_string();
                let done = done.rechecked_by(move || match me.upgrade() {
                    Some(exec) => exec.target.sessions_gate(&dev).refusal(),
                    None => Some(ActRefusal::StartFailed),
                });
                self.target.start_session(plan, done);
            }
        }
    }

    /// The switch, then one of the device's session starts.
    fn admit_session_start(&self, device_id: &str, now: Instant) -> Result<(), ActRefusal> {
        if let Some(reason) = self.target.sessions_gate(device_id).refusal() {
            return Err(reason);
        }
        let mut st = self.state.lock().unwrap();
        let starts = st.session_starts.entry(device_id.to_string()).or_default();
        if !starts.take(now) {
            return Err(ActRefusal::RateLimited);
        }
        Ok(())
    }

    /// A session's start has ended: its tag, or why there is no session.
    fn session_ended(&self, device_id: &str, action_id: &str, result: Result<String, ActRefusal>) {
        let (state, reason) = match result {
            Ok(tag) => {
                let key = (device_id.to_string(), action_id.to_string());
                if let Some(seen) = self.state.lock().unwrap().seen.get_mut(&key) {
                    if !seen.state.is_terminal() {
                        seen.tag = tag;
                    }
                }
                (ActState::SessionStarted, None)
            }
            Err(ActRefusal::MayHaveReached) => (ActState::Lost, Some(ActRefusal::MayHaveReached)),
            Err(reason) => (ActState::Refused, Some(reason)),
        };
        self.settle(device_id, action_id, state, reason);
    }

    /// The line kind and label of a Perri verb's lines (`None` for any other).
    /// The decision is looked up for its label only once the signature is
    /// `verified`.
    fn perri_facts(&self, action: &Action<'_>, verified: bool) -> Option<PerriFacts> {
        match action.kind {
            ActKind::PerriStart => Some(PerriFacts {
                line: Some(ActivityKind::StartedReview),
                ..PerriFacts::default()
            }),
            ActKind::PerriDecide => {
                let d = action.perri_decide?;
                Some(PerriFacts {
                    line: Some(perri_answer_kind(d.answer)),
                    focus: verified
                        .then(|| self.target.perri_focus_label(d.decision_id))
                        .flatten(),
                    run_id: None,
                })
            }
            ActKind::PerriAuto => Some(PerriFacts {
                line: Some(match action.perri_auto?.op {
                    AutoOp::Reconfirm => ActivityKind::AutoModeReconfirmed,
                    _ => ActivityKind::AutoModeOn,
                }),
                ..PerriFacts::default()
            }),
            _ => None,
        }
    }

    /// A signed arm or keep-on: the permission decides; this only maps its
    /// answer.
    fn do_perri_auto(&self, device_id: &str, name: &str, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let done = match action.perri_auto {
            Some(a) => self
                .target
                .perri_auto_arm(a.op, a.scope_digest, name)
                .map(|()| a.op),
            None => Err(ActRefusal::Malformed),
        };
        match done {
            Ok(op) => self.settle_with(
                device_id,
                action_id,
                ActState::Answered,
                None,
                Some(name.to_string()),
                Some(
                    match op {
                        AutoOp::Reconfirm => "reconfirmed",
                        _ => "on",
                    }
                    .to_string(),
                ),
            ),
            Err(reason) => self.settle(device_id, action_id, ActState::Refused, Some(reason)),
        }
    }

    /// The unsigned off (personal and work hosts alike). It needs no proof, no
    /// acceptance and no allowance, because all it can do is stop auto mode;
    /// so its only checks are that it names this Mac and an action id. The
    /// device's name is the primary's word. The same off again is told what the
    /// first came to, so a late copy cannot turn off a permission given since. An
    /// id another action used is no copy: that off is applied, never answered
    /// from the other action's record.
    fn auto_off(&self, device_id: &str, host: &str, action_id: &str, name: Option<&str>) {
        if !proof::is_action_id(action_id) || host != self.host {
            warn!("an auto-mode off that names no action here was refused");
            return self.answer(
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
                self.clock.wall_ms(),
            );
        }
        let name = name
            .map(|n| loggable(n, LOG_DEVICE_ID_MAX))
            .or_else(|| self.target.device_name(device_id))
            .unwrap_or_else(|| device_id.to_string());
        let key = (device_id.to_string(), action_id.to_string());
        let extra = |name: String| Extra {
            by: Some(name),
            choice: Some("off".to_string()),
            ..Extra::default()
        };
        let before = {
            let st = self.state.lock().unwrap();
            let seen = st.seen.get(&key);
            seen.map(|s| (s.is_auto_off(), s.at_ms, s.device_name.clone()))
        };
        if let Some((true, at_ms, by)) = before {
            return self.answer_with(action_id, ActState::Answered, None, at_ms, extra(by));
        }
        let at_ms = self.clock.wall_ms();
        match self.target.perri_auto_off(&name) {
            Ok(was_on) => {
                // Another action's record under this id stays that action's.
                if before.is_none() {
                    self.remember_off(key, &name, at_ms);
                }
                // One line when it did something: a flood of offs writes none.
                if was_on {
                    self.log.append(&self.entry(
                        device_id,
                        &name,
                        super::perri::PERRI_TAG,
                        ActivityKind::AutoModeOff,
                        action_id,
                        Some(ActState::Answered),
                        None,
                    ));
                }
                self.answer_with(action_id, ActState::Answered, None, at_ms, extra(name));
            }
            // Not remembered: the next try may work.
            Err(reason) => self.answer(action_id, ActState::Refused, Some(reason), at_ms),
        }
    }

    /// Keep an off's result for a resend: [`ACT_DEDUPE_TTL`], and at most
    /// [`MAX_OFFS_REMEMBERED`] of them (an off costs a device nothing, so its
    /// record must be bounded by itself).
    fn remember_off(&self, key: (String, String), name: &str, at_ms: u64) {
        let now = self.clock.mono();
        let mut st = self.state.lock().unwrap();
        st.seen.retain(|_, s| {
            !s.is_auto_off() || now.saturating_duration_since(s.changed) < ACT_DEDUPE_TTL
        });
        if st.seen.values().filter(|s| s.is_auto_off()).count() >= MAX_OFFS_REMEMBERED {
            let oldest = st
                .seen
                .iter()
                .filter(|(_, s)| s.is_auto_off())
                .min_by_key(|(_, s)| s.changed)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                st.seen.remove(&k);
            }
        }
        st.seen.insert(
            key,
            Seen {
                state: ActState::Answered,
                reason: None,
                at_ms,
                changed: now,
                kind: ActKind::PerriAuto,
                tag: super::perri::PERRI_TAG.to_string(),
                device_name: name.to_string(),
                by: Some(name.to_string()),
                choice: Some("off".to_string()),
                own: None,
                images: (0, 0),
                op: None,
                revision: None,
                perri: None,
                agent: None,
            },
        );
    }

    /// A start: the runner decides; this only maps its answer. A run that is
    /// accepted is `queued`: its preflight failures reach the device as the
    /// run card's `failed`, never in this result.
    fn do_perri_start(&self, device_id: &str, name: &str, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let (state, run_id) = match self.target.perri_start(name) {
            PerriStartResult::Started { run_id } => (ActState::RunStarted, run_id),
            PerriStartResult::InProgress { run_id } => (ActState::RunInProgress, run_id),
            PerriStartResult::Unavailable => {
                return self.settle(
                    device_id,
                    action_id,
                    ActState::Refused,
                    Some(ActRefusal::PerriUnavailable),
                )
            }
        };
        if let Some(seen) = self
            .state
            .lock()
            .unwrap()
            .seen
            .get_mut(&(device_id.to_string(), action_id.to_string()))
        {
            seen.perri.get_or_insert_with(PerriFacts::default).run_id = Some(run_id);
        }
        self.settle(device_id, action_id, state, None);
    }

    /// A decide: the store decides, atomically, from the held record; this only
    /// maps its answer. The executor never builds a review.
    fn do_perri_decide(&self, device_id: &str, name: &str, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let Some(d) = action.perri_decide else {
            return self.settle(
                device_id,
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
            );
        };
        let result = self.target.perri_decide(&DeviceAnswer {
            id: d.decision_id,
            nonce: d.nonce,
            card_digest: d.card_digest,
            review_digest: d.review_digest,
            answer: d.answer,
            signed_at_ms: action.proof.created_at_ms,
            device_name: name,
        });
        let refused = |reason| self.settle(device_id, action_id, ActState::Refused, Some(reason));
        match result {
            PerriAnswerResult::Accepted => self.settle_with(
                device_id,
                action_id,
                ActState::Answered,
                None,
                Some(name.to_string()),
                Some(d.answer.as_str().to_string()),
            ),
            PerriAnswerResult::AnsweredElsewhere { by, answer } => self.settle_with(
                device_id,
                action_id,
                ActState::AnsweredElsewhere,
                None,
                Some(by.name),
                Some(answer.as_str().to_string()),
            ),
            PerriAnswerResult::NotOpen => refused(ActRefusal::NotOpen),
            PerriAnswerResult::Stale => refused(ActRefusal::DecisionStale),
            PerriAnswerResult::ClockSkew => refused(ActRefusal::ClockSkew),
            PerriAnswerResult::Changed => refused(ActRefusal::DecisionChanged),
            PerriAnswerResult::NotAnswerable => refused(ActRefusal::NotAnswerable),
            PerriAnswerResult::SaveFailed => refused(ActRefusal::PerriUnavailable),
        }
    }

    /// A change to the Perri queue: the store decides, from its own ledger;
    /// this only maps its answer to what the device is told. Nothing is
    /// written to GitHub.
    fn do_perri_queue(&self, device_id: &str, name: &str, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let Some(op) = action.perri_queue.as_ref().and_then(queue_op) else {
            return self.settle(
                device_id,
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
            );
        };
        match self
            .target
            .perri_queue(op, SetBy::operator(&actor_label(name)))
        {
            Ok(applied) => {
                if let Some(seen) = self
                    .state
                    .lock()
                    .unwrap()
                    .seen
                    .get_mut(&(device_id.to_string(), action_id.to_string()))
                {
                    seen.revision = applied.revision;
                }
                self.settle(device_id, action_id, ActState::Answered, None);
            }
            Err(e) => self.settle(device_id, action_id, ActState::Refused, Some(refusal_of(e))),
        }
    }

    /// A decide: the registry decides, atomically, from the open request
    /// itself; this only maps its answer to what the device is told. What the
    /// device is told of its own pick is its own choice id, never the card.
    fn do_decide(&self, device_id: &str, name: &str, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let Some(d) = action.decide else {
            return self.settle(
                device_id,
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
            );
        };
        let result = self.target.decide(
            &DeviceDecide {
                tag: action.tag,
                request_id: d.request_id,
                card_digest: d.card_digest,
                answer: d.answer,
                signed_at_ms: action.proof.created_at_ms,
                device_name: name,
            },
            device_id,
        );
        let refused = |reason| self.settle(device_id, action_id, ActState::Refused, Some(reason));
        match result {
            DeviceDecideResult::Applied => self.settle_with(
                device_id,
                action_id,
                ActState::Answered,
                None,
                Some(name.to_string()),
                match d.answer {
                    DeviceDecisionAnswer::Choice { choice_id } => Some(choice_id.clone()),
                    _ => None,
                },
            ),
            DeviceDecideResult::AnsweredElsewhere { by, choice } => self.settle_with(
                device_id,
                action_id,
                ActState::AnsweredElsewhere,
                None,
                Some(by.unwrap_or_else(|| self.host.clone())),
                choice,
            ),
            DeviceDecideResult::TimedOut => refused(ActRefusal::TimedOut),
            DeviceDecideResult::NotPending => refused(ActRefusal::NotPending),
            DeviceDecideResult::RequestChanged => refused(ActRefusal::RequestChanged),
            DeviceDecideResult::NotAnswerable => refused(ActRefusal::NotAnswerable),
            DeviceDecideResult::Malformed => refused(ActRefusal::Malformed),
            DeviceDecideResult::ClockSkew => refused(ActRefusal::ClockSkew),
            DeviceDecideResult::WrongTag | DeviceDecideResult::FocusClosed => {
                refused(ActRefusal::FocusClosed)
            }
        }
    }

    /// An approve: the broker decides, atomically, from the held request
    /// itself; this only maps its answer to what the device is told. The
    /// device never supplies a decision kind, a rule or a note.
    fn do_approve(
        &self,
        device_id: &str,
        name: &str,
        kind: DeviceKind,
        action: &Action<'_>,
        not_before_ms: u64,
    ) {
        let action_id = action.proof.action_id.as_str();
        let Some(a) = action.approve else {
            return self.settle(
                device_id,
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
            );
        };
        let decision = match a.answer {
            DeviceApproveAnswer::AllowOnce => DeviceDecision::AllowOnce,
            DeviceApproveAnswer::Deny => DeviceDecision::Deny,
            DeviceApproveAnswer::Unknown => {
                return self.refuse_received(
                    device_id,
                    action.tag,
                    a.card_id,
                    action_id,
                    ActRefusal::Malformed,
                )
            }
        };
        let result = self.target.approve(&DeviceApprove {
            tag: action.tag,
            card_id: a.card_id,
            nonce: a.nonce,
            card_digest: a.card_digest,
            signed_at_ms: action.proof.created_at_ms,
            not_before_ms,
            decision,
            device_name: name,
            device_kind: kind,
        });
        let refused = |reason| {
            self.refuse_received(device_id, action.tag, a.card_id, action_id, reason);
        };
        match result {
            DeviceApproveResult::Applied { .. } => self.settle_with(
                device_id,
                action_id,
                ActState::Answered,
                None,
                Some(name.to_string()),
                Some(decision.as_str().to_string()),
            ),
            DeviceApproveResult::AnsweredElsewhere { by, choice } => self.settle_with(
                device_id,
                action_id,
                ActState::AnsweredElsewhere,
                None,
                Some(by.unwrap_or_else(|| self.host.clone())),
                choice.map(|c| c.as_str().to_string()),
            ),
            DeviceApproveResult::TimedOut => refused(ActRefusal::TimedOut),
            DeviceApproveResult::NotPending => refused(ActRefusal::NotPending),
            DeviceApproveResult::RequestChanged => refused(ActRefusal::RequestChanged),
            DeviceApproveResult::ClockSkew => refused(ActRefusal::ClockSkew),
            DeviceApproveResult::DenyOnly(_) => refused(ActRefusal::DenyOnly),
            DeviceApproveResult::WrongTag => refused(ActRefusal::FocusClosed),
        }
    }

    /// A refusal of an approve that was already recorded as received: the
    /// action's last word, and a `device_approval_refused` audit event.
    fn refuse_received(
        &self,
        device_id: &str,
        tag: &str,
        card_id: &str,
        action_id: &str,
        reason: ActRefusal,
    ) {
        self.target.audit_refusal(tag, card_id, device_id, reason);
        self.settle(device_id, action_id, ActState::Refused, Some(reason));
    }

    /// An answer to a question. A held `AskUserQuestion` goes through the
    /// broker's questions-only method (which refuses every other tool); a card
    /// with no held request is answered by sending its option's label as a
    /// device message, once no later user turn has answered it.
    fn do_answer(&self, device_id: &str, name: &str, kind: DeviceKind, action: &Action<'_>) {
        let action_id = action.proof.action_id.as_str();
        let Some(a) = action.answer else {
            return self.settle(
                device_id,
                action_id,
                ActState::Refused,
                Some(ActRefusal::Malformed),
            );
        };
        let tag = action.tag;
        let label = a.option_label;
        let refused = |reason| self.settle(device_id, action_id, ActState::Refused, Some(reason));
        if let Some(tool_use_id) = a.tool_use_id {
            if self.answer_through_broker(device_id, name, action, tool_use_id) {
                return;
            }
        }
        let Some(turn_id) = action.turn_id else {
            return refused(ActRefusal::Malformed);
        };
        let Some(card) = self.target.card(tag, turn_id, a.block_index) else {
            return refused(ActRefusal::Malformed);
        };
        if card.multi_select
            || card
                .options
                .get(a.option_index as usize)
                .map(String::as_str)
                != Some(label)
        {
            return refused(ActRefusal::Malformed);
        }
        // The card's own tool-use id decides, never the device's: a question
        // still held on this Mac goes through the question path, whatever the
        // device said (or left out), so its rules cannot be skipped.
        if let Some(card_id) = card.tool_use_id.as_deref() {
            if self.answer_through_broker(device_id, name, action, card_id) {
                return;
            }
        }
        if let Some(later) = card.later {
            let choice = card.options.contains(&later.text).then_some(later.text);
            return self.settle_with(
                device_id,
                action_id,
                ActState::AnsweredElsewhere,
                None,
                Some(later.device.unwrap_or_else(|| self.host.clone())),
                choice,
            );
        }
        // Answered already through this daemon (queued behind a busy turn, so
        // the transcript does not show it yet): the first answer stands.
        if let Some((by, choice)) = self.card_answered(tag, turn_id, a.block_index) {
            return self.settle_with(
                device_id,
                action_id,
                ActState::AnsweredElsewhere,
                None,
                Some(by),
                choice,
            );
        }
        if let Err(reason) = check_text(label) {
            return refused(reason);
        }
        let outcomes = self.outcomes.clone();
        let (dev, act) = (device_id.to_string(), action_id.to_string());
        let hook = OutcomeHook::new(move |o| {
            let _ = outcomes.send((dev.clone(), act.clone(), o));
        });
        let sender = DeviceSender {
            device_id: device_id.to_string(),
            device_name: name.to_string(),
            device_kind: kind,
            action_id: action_id.to_string(),
            client_build: self.current_build(),
        };
        match self.target.send(tag, label, &[], sender, hook) {
            Ok(()) => {
                self.state.lock().unwrap().answered_cards.insert(
                    (tag.to_string(), turn_id.to_string(), a.block_index),
                    (device_id.to_string(), action_id.to_string()),
                );
            }
            Err(e) => {
                warn!(%action_id, "a card answer could not be sent: {e:#}");
                refused(ActRefusal::SessionEnded);
            }
        }
    }

    /// The question path: the broker's questions-only answer for the held
    /// request `tool_use_id`, with the single-question, single-select and
    /// own-option rules. Returns false when nothing is held under that id.
    fn answer_through_broker(
        &self,
        device_id: &str,
        name: &str,
        action: &Action<'_>,
        tool_use_id: &str,
    ) -> bool {
        let action_id = action.proof.action_id.as_str();
        let Some(a) = action.answer else {
            return false;
        };
        let tag = action.tag;
        let label = a.option_label;
        let refused = |reason| self.settle(device_id, action_id, ActState::Refused, Some(reason));
        let held = self.target.held_question(tag, tool_use_id);
        let question = match &held {
            Some(HeldQuestion {
                question: Some((question, options)),
            }) => {
                if options.get(a.option_index as usize).map(String::as_str) != Some(label) {
                    refused(ActRefusal::Malformed);
                    return true;
                }
                question.clone()
            }
            // Not a question (or no held request): the broker decides, and
            // refuses anything that is not an answerable `AskUserQuestion`.
            _ => String::new(),
        };
        let answers = vec![QuestionAnswer {
            question,
            selected: vec![label.to_string()],
            other: None,
        }];
        match self.target.answer_held(tag, tool_use_id, answers, name) {
            DeviceAnswerResult::Applied { outcome } if outcome == "answered" => {
                self.settle_with(
                    device_id,
                    action_id,
                    ActState::Answered,
                    None,
                    Some(name.to_string()),
                    Some(label.to_string()),
                );
                true
            }
            DeviceAnswerResult::Applied { .. } | DeviceAnswerResult::Ended { .. } => {
                refused(ActRefusal::SessionEnded);
                true
            }
            DeviceAnswerResult::AlreadyAnswered { by, choice } => {
                self.settle_with(
                    device_id,
                    action_id,
                    ActState::AnsweredElsewhere,
                    None,
                    Some(by.unwrap_or_else(|| self.host.clone())),
                    choice,
                );
                true
            }
            DeviceAnswerResult::InvalidAnswer => {
                refused(ActRefusal::Malformed);
                true
            }
            DeviceAnswerResult::NotAQuestion | DeviceAnswerResult::NotAnswerable => {
                refused(ActRefusal::NotAnswerable);
                true
            }
            DeviceAnswerResult::WrongTag => {
                refused(ActRefusal::FocusClosed);
                true
            }
            // No held request: the card in the transcript, if any.
            DeviceAnswerResult::NotFound => false,
        }
    }

    /// Who answered card (`tag`, `turn_id`, `block_index`) through this
    /// executor and with what, while that answer still stands (queued,
    /// delivered). An answer that did not go in (taken back, stopped, refused,
    /// lost) frees the card again.
    fn card_answered(
        &self,
        tag: &str,
        turn_id: &str,
        block_index: u32,
    ) -> Option<(String, Option<String>)> {
        let mut st = self.state.lock().unwrap();
        let key = (tag.to_string(), turn_id.to_string(), block_index);
        let first = st.answered_cards.get(&key)?.clone();
        let standing = st.seen.get(&first).filter(|s| {
            matches!(
                s.state,
                ActState::Received
                    | ActState::Queued
                    | ActState::Delivered
                    | ActState::Answered
                    | ActState::AnsweredElsewhere
            )
        });
        match standing {
            Some(s) => Some((s.device_name.clone(), s.choice.clone())),
            None => {
                st.answered_cards.remove(&key);
                None
            }
        }
    }

    /// A device message moved on in the session.
    fn on_outcome(&self, device_id: &str, action_id: &str, outcome: DeviceOutcome) {
        let is_answer = self
            .state
            .lock()
            .unwrap()
            .seen
            .get(&(device_id.to_string(), action_id.to_string()))
            .is_some_and(|s| s.kind == ActKind::Answer);
        if is_answer && outcome == DeviceOutcome::Delivered {
            let (name, choice) = {
                let st = self.state.lock().unwrap();
                st.seen
                    .get(&(device_id.to_string(), action_id.to_string()))
                    .map(|s| (s.device_name.clone(), s.choice.clone()))
                    .unwrap_or_default()
            };
            return self.settle_with(
                device_id,
                action_id,
                ActState::Answered,
                None,
                Some(name),
                choice,
            );
        }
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
        self.settle_with(device_id, action_id, state, reason, None, None);
    }

    /// [`Self::settle`], with who answered and what (answers only).
    fn settle_with(
        &self,
        device_id: &str,
        action_id: &str,
        state: ActState,
        reason: Option<ActRefusal>,
        by: Option<String>,
        choice: Option<String>,
    ) {
        let at_ms = self.clock.wall_ms();
        let (kind, tag, name, by, choice, own, images, op, revision, perri, agent) = {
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
            // An answer's own words replace what was filled in on receipt (the
            // device's pick): `choice` is None when the answer was not one of its labels.
            if matches!(state, ActState::Answered | ActState::AnsweredElsewhere) {
                seen.by = by;
                seen.choice = choice;
            }
            (
                seen.kind,
                seen.tag.clone(),
                seen.device_name.clone(),
                seen.by.clone(),
                seen.choice.clone(),
                seen.own,
                seen.images,
                seen.op,
                seen.revision,
                seen.perri.clone(),
                seen.agent.clone(),
            )
        };
        let line_kind = match (kind, own, perri.as_ref().and_then(|p| p.line)) {
            (ActKind::SessionCreate, ..) => ActivityKind::StartedSession,
            _ if state == ActState::Refused => ActivityKind::RefusedAction,
            (ActKind::Approve, Some(own), _) => approve_activity_kind(own, state),
            // A Perri decide's lines say what it answered.
            (_, _, Some(line)) => line,
            _ => activity_kind(kind, state),
        };
        let result = (state != ActState::Unknown).then_some(state);
        let mut line = self.entry(device_id, &name, &tag, line_kind, action_id, result, reason);
        (line.image_count, line.image_bytes) = images;
        line.op = op.map(str::to_owned);
        line.agent = agent;
        if let Some(p) = &perri {
            line.focus_label = p.focus.clone();
        }
        self.log.append(&line);
        let answered = matches!(state, ActState::Answered | ActState::AnsweredElsewhere);
        let started = matches!(state, ActState::RunStarted | ActState::RunInProgress);
        self.answer_with(
            action_id,
            state,
            reason,
            at_ms,
            Extra {
                by: by.filter(|_| answered),
                choice: choice.filter(|_| answered),
                revision: revision.filter(|_| state == ActState::Answered),
                run_id: perri.and_then(|p| p.run_id).filter(|_| started),
                tag: (state == ActState::SessionStarted).then_some(tag),
            },
        );
    }

    /// Refuse `action` with `reason`: logged, told, and remembered only when it
    /// came signed by the accepted key (a forged one must not poison the id).
    fn refuse(&self, device_id: &str, name: &str, action: &Action<'_>, reason: ActRefusal) {
        let action_id = action.proof.action_id.as_str();
        warn!(
            action_id = %loggable(action_id, LOG_ACTION_ID_MAX),
            reason = reason.as_str(),
            "a device action was refused"
        );
        if let Some(a) = action.approve {
            self.target
                .audit_refusal(action.tag, a.card_id, device_id, reason);
        }
        self.log_refusal(device_id, name, action.tag, action_id, Some(reason));
        self.answer(
            action_id,
            ActState::Refused,
            Some(reason),
            self.clock.wall_ms(),
        );
    }

    /// Does `action`'s signature verify for the key this Mac knows `device_id` by?
    fn signed_by_known_key(&self, device_id: &str, action: &Action<'_>) -> bool {
        self.target
            .known_key(device_id)
            .is_some_and(|key| action.verify(&key, device_id, &self.host))
    }

    /// Refuse an approve for good. The refusal is the action id's last word:
    /// written to the seen record (kept [`ACT_DEDUPE_TTL`], 10 minutes, though
    /// a proof is valid for only [`super::ACT_APPROVAL_EXPIRY`], 60 s) and to the log,
    /// so a repeat of the same signed frame, after the gate opened again or a
    /// restart, is told this refusal and never decided. Any other verb is
    /// refused as before.
    ///
    /// `verified`: the signature was checked against the accepted key. An
    /// unverified refusal (the device is not accepted here) is kept only for a
    /// device this Mac knows, so a stranger cannot fill the record, and its log
    /// line goes through the flood gate. A verified one is always written
    /// (rate-limited ones through the gate: the limiter's own refusals must
    /// not be a way to flood the log). The line holds closed facts only: ids,
    /// the tag, the result and the reason, never a card's text, nonce or digest.
    fn refuse_approve(
        &self,
        device_id: &str,
        name: &str,
        action: &Action<'_>,
        reason: ActRefusal,
        verified: bool,
    ) {
        let approve = action.approve.filter(|_| action.kind == ActKind::Approve);
        let decided = action.decide.is_some() && action.kind == ActKind::Decide;
        let queued = action.perri_queue.is_some() && action.kind == ActKind::PerriQueue;
        let perri = self.perri_facts(action, verified);
        // The agent only in the form of one: a refusal may come before any check.
        let agent = action
            .session
            .map(|c| c.agent.to_string())
            .filter(|a| is_agent_name(a));
        let creating = action.kind == ActKind::SessionCreate;
        if approve.is_none() && !decided && !queued && !creating && perri.is_none() {
            return self.refuse(device_id, name, action, reason);
        }
        let action_id = action.proof.action_id.as_str();
        warn!(
            action_id = %loggable(action_id, LOG_ACTION_ID_MAX),
            reason = reason.as_str(),
            "a device approve or decide was refused"
        );
        if let Some(approve) = approve {
            self.target
                .audit_refusal(action.tag, approve.card_id, device_id, reason);
        }
        // The kind of the line says what the action was: that is what tells a
        // restart this line is its last word (see `reload`).
        let kept_kind = match (
            approve.map(|a| a.answer),
            perri.as_ref().and_then(|p| p.line),
        ) {
            (Some(DeviceApproveAnswer::Deny), _) => ActivityKind::DeniedRequest,
            (Some(_), _) => ActivityKind::ApprovedRequest,
            (None, Some(line)) => line,
            (None, None) if creating => ActivityKind::StartedSession,
            (None, None) if queued => ActivityKind::ChangedReviewQueue,
            (None, None) => ActivityKind::AnsweredDecision,
        };
        let focus = perri.as_ref().and_then(|p| p.focus.clone());
        let op = action.perri_queue.and_then(|q| q.op_word());
        let at_ms = self.clock.wall_ms();
        let keep = verified;
        if keep {
            let mono = self.clock.mono();
            self.state
                .lock()
                .unwrap()
                .seen
                .entry((device_id.to_string(), action_id.to_string()))
                .or_insert(Seen {
                    state: ActState::Refused,
                    reason: Some(reason),
                    at_ms,
                    changed: mono,
                    kind: action.kind,
                    tag: action.tag.to_string(),
                    device_name: name.to_string(),
                    by: None,
                    choice: None,
                    own: approve.map(|a| a.answer),
                    images: (0, 0),
                    op,
                    revision: None,
                    perri,
                    agent: agent.clone(),
                });
        }
        let line = |kind| {
            let mut line = self.entry(
                device_id,
                name,
                action.tag,
                kind,
                action_id,
                Some(ActState::Refused),
                Some(reason),
            );
            line.op = op
                .filter(|_| kind == ActivityKind::ChangedReviewQueue)
                .map(str::to_owned);
            line.agent = agent.clone();
            if kind == kept_kind && focus.is_some() {
                line.focus_label = focus.clone();
            }
            line
        };
        if keep && verified && reason != ActRefusal::RateLimited {
            self.log.append(&line(kept_kind));
        } else if self.admit(GateClass::Refusal, device_id) {
            self.log.append(&line(if keep {
                kept_kind
            } else {
                ActivityKind::RefusedAction
            }));
        }
        self.answer(action_id, ActState::Refused, Some(reason), at_ms);
    }

    /// Refuse a frame that names no action this executor can identify (an
    /// unknown verb, or a field too long to log).
    fn refuse_unidentified(&self, device_id: &str, msg: &ClientMsg) {
        let _ = msg;
        warn!("a device action of an unknown verb was refused");
        let name = self.target.device_name(device_id).unwrap_or_default();
        self.log_refusal(device_id, &name, "", "", Some(ActRefusal::Malformed));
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
        let answers: Vec<StatusAnswer> = {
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
                        Some(s) => {
                            let tag = (s.state == ActState::SessionStarted).then(|| s.tag.clone());
                            (id.clone(), s.state, s.reason, s.at_ms, tag)
                        }
                        None => (
                            id.clone(),
                            ActState::Unknown,
                            None,
                            self.clock.wall_ms(),
                            None,
                        ),
                    },
                )
                .collect()
        };
        let _ = host;
        // A status read is not an action: it is counted, with one line for the
        // first of each window, never one line each.
        let name = self.target.device_name(device_id).unwrap_or_default();
        if self.admit(GateClass::Status, device_id) {
            self.log.append(&self.entry(
                device_id,
                &name,
                "",
                ActivityKind::Status,
                "",
                None,
                None,
            ));
        }
        for (id, state, reason, at_ms, tag) in answers {
            let extra = Extra {
                tag,
                ..Extra::default()
            };
            self.answer_with(&id, state, reason, at_ms, extra);
        }
    }

    /// A refusal the primary made for an action addressed here (its audit
    /// notice), for this Mac's Device activity log. A frame from the primary
    /// is not trusted with the log: every field is bounded, the lines are
    /// counted past a few per window, and a reason only the end of a received
    /// action can carry (which would make the line outlast the others) is
    /// not taken.
    pub fn audit(&self, device_id: &str, tag: &str, action_id: &str, reason: ActRefusal) {
        if self.egress != Egress::Personal || is_outcome_reason(reason) {
            return;
        }
        self.flush_suppressed();
        let name = self.target.device_name(device_id).unwrap_or_default();
        self.log_refusal(device_id, &name, tag, action_id, Some(reason));
    }

    fn answer(&self, action_id: &str, state: ActState, reason: Option<ActRefusal>, at_ms: u64) {
        self.answer_with(action_id, state, reason, at_ms, Extra::default());
    }

    fn answer_with(
        &self,
        action_id: &str,
        state: ActState,
        reason: Option<ActRefusal>,
        at_ms: u64,
        Extra {
            by,
            choice,
            revision,
            run_id,
            tag,
        }: Extra,
    ) {
        // An id too long to be one is not echoed back.
        let action_id = if action_id.len() > LOG_ACTION_ID_MAX {
            ""
        } else {
            action_id
        };
        let msg = ServerMsg::DeviceActResult {
            action_id: action_id.to_string(),
            host: self.host.clone(),
            state,
            reason,
            at_ms,
            server_time_ms: self.clock.wall_ms(),
            by: by.map(|b| chat_safe::redacted_name(b, QUESTION_TEXT_CAP, &self.host)),
            choice: choice.map(|c| chat_safe::redacted_name(c, QUESTION_TEXT_CAP, &self.host)),
            revision,
            run_id,
            tag,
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
        // Everything a peer or a device supplied is bounded here, once, so no
        // line can be made long by what it names.
        ActivityEntry {
            ts: self.clock.now_utc(),
            device_id: loggable(device_id, LOG_DEVICE_ID_MAX),
            device_name: loggable(device_name, LOG_DEVICE_ID_MAX),
            host: self.host.clone(),
            tag: loggable(tag, LOG_TAG_MAX),
            // Never for a session's start: its label and project are not logged.
            focus_label: (kind != ActivityKind::StartedSession
                && !tag.is_empty()
                && tag.len() <= LOG_TAG_MAX)
                .then(|| self.target.focus_label(tag))
                .flatten(),
            kind,
            action_id: loggable(action_id, LOG_ACTION_ID_MAX),
            result,
            reason,
            suppressed: 0,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: None,
        }
    }

    /// May a line of `class` for `device_id` be written now? (Else it is
    /// counted, and reported later by [`Self::flush_suppressed`].)
    fn admit(&self, class: GateClass, device_id: &str) -> bool {
        let now = self.clock.mono();
        self.state
            .lock()
            .unwrap()
            .gate
            .admit(class, &loggable(device_id, LOG_DEVICE_ID_MAX), now)
    }

    /// Write a refusal line, if the flood gate lets it through.
    fn log_refusal(
        &self,
        device_id: &str,
        device_name: &str,
        tag: &str,
        action_id: &str,
        reason: Option<ActRefusal>,
    ) {
        if !self.admit(GateClass::Refusal, device_id) {
            return;
        }
        self.log.append(&self.entry(
            device_id,
            device_name,
            tag,
            ActivityKind::RefusedAction,
            action_id,
            Some(ActState::Refused),
            reason,
        ));
    }

    /// Write one line for each device whose window ended with refusals or
    /// status reads left out: how many.
    fn flush_suppressed(&self) {
        let now = self.clock.mono();
        let overdue = self.state.lock().unwrap().gate.drain_overdue(now);
        for (class, device_id, count) in overdue {
            let (kind, result) = match class {
                GateClass::Refusal => (ActivityKind::RefusedAction, Some(ActState::Refused)),
                GateClass::Status => (ActivityKind::Status, None),
            };
            let mut entry = self.entry(&device_id, "", "", kind, "", result, None);
            entry.suppressed = count;
            self.log.append(&entry);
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
        (images, op): ((u32, u64), Option<&'static str>),
        focus: Option<String>,
        agent: Option<String>,
    ) {
        let result = (state != ActState::Unknown).then_some(state);
        let mut entry = self.entry(device_id, device_name, tag, kind, action_id, result, reason);
        (entry.image_count, entry.image_bytes) = images;
        entry.op = op.map(str::to_owned);
        entry.agent = agent;
        if focus.is_some() {
            entry.focus_label = focus;
        }
        self.log.append(&entry);
    }
}

/// The log kind of an action's line in `state`.
fn activity_kind(kind: ActKind, state: ActState) -> ActivityKind {
    match (kind, state) {
        (ActKind::SessionCreate, _) => ActivityKind::StartedSession,
        (_, ActState::Refused) => ActivityKind::RefusedAction,
        (ActKind::Send, _) => ActivityKind::SentMessage,
        (ActKind::Stop, _) => ActivityKind::StoppedTurn,
        (ActKind::Answer, _) => ActivityKind::AnsweredQuestion,
        (ActKind::Approve, _) => ActivityKind::ApprovedRequest,
        (ActKind::Decide, _) => ActivityKind::AnsweredDecision,
        (ActKind::PerriQueue, _) => ActivityKind::ChangedReviewQueue,
        (ActKind::PerriStart, _) => ActivityKind::StartedReview,
        (ActKind::PerriDecide, _) => ActivityKind::ApprovedPr,
        (ActKind::PerriAuto, _) => ActivityKind::AutoModeOn,
    }
}

/// The log kind of a Perri decide's lines: what the device answered.
fn perri_answer_kind(answer: Answer) -> ActivityKind {
    match answer {
        Answer::RequestChanges => ActivityKind::RequestedChanges,
        Answer::Leave => ActivityKind::LeftReview,
        _ => ActivityKind::ApprovedPr,
    }
}

/// A Perri verb's facts as its log line holds them (a restart's view).
fn perri_facts_of(kind: ActivityKind, focus: Option<&str>) -> Option<PerriFacts> {
    matches!(
        kind,
        ActivityKind::StartedReview
            | ActivityKind::ApprovedPr
            | ActivityKind::RequestedChanges
            | ActivityKind::LeftReview
            | ActivityKind::AutoModeOn
            | ActivityKind::AutoModeReconfirmed
    )
    .then(|| PerriFacts {
        line: Some(kind),
        focus: focus.map(str::to_owned),
        run_id: None,
    })
}

/// One `DeviceActStatus` answer: id, state, reason, when, and a started
/// session's tag.
type StatusAnswer = (String, ActState, Option<ActRefusal>, u64, Option<String>);

/// What an answer to the device carries beyond its state.
#[derive(Debug, Clone, Default)]
struct Extra {
    by: Option<String>,
    choice: Option<String>,
    revision: Option<u64>,
    run_id: Option<String>,
    tag: Option<String>,
}

/// The log kind of an approve's line: what this device itself answered.
fn approve_activity_kind(own: DeviceApproveAnswer, state: ActState) -> ActivityKind {
    match (own, state) {
        (_, ActState::Refused) => ActivityKind::RefusedAction,
        (DeviceApproveAnswer::Deny, _) => ActivityKind::DeniedRequest,
        _ => ActivityKind::ApprovedRequest,
    }
}

/// The answer an approve's `received` line stands for.
fn own_of(kind: ActivityKind) -> Option<DeviceApproveAnswer> {
    match kind {
        ActivityKind::ApprovedRequest => Some(DeviceApproveAnswer::AllowOnce),
        ActivityKind::DeniedRequest => Some(DeviceApproveAnswer::Deny),
        _ => None,
    }
}

/// The action kind of a `received` line (`None`: not an action's line).
fn kind_of(kind: ActivityKind) -> Option<ActKind> {
    match kind {
        ActivityKind::SentMessage => Some(ActKind::Send),
        ActivityKind::StoppedTurn => Some(ActKind::Stop),
        ActivityKind::AnsweredQuestion => Some(ActKind::Answer),
        ActivityKind::ApprovedRequest | ActivityKind::DeniedRequest => Some(ActKind::Approve),
        ActivityKind::AnsweredDecision => Some(ActKind::Decide),
        ActivityKind::ChangedReviewQueue => Some(ActKind::PerriQueue),
        ActivityKind::StartedReview => Some(ActKind::PerriStart),
        ActivityKind::ApprovedPr | ActivityKind::RequestedChanges | ActivityKind::LeftReview => {
            Some(ActKind::PerriDecide)
        }
        ActivityKind::AutoModeOn | ActivityKind::AutoModeReconfirmed => Some(ActKind::PerriAuto),
        ActivityKind::StartedSession => Some(ActKind::SessionCreate),
        // An off, and what auto mode did by itself, are single lines: no
        // `received` line opens them.
        ActivityKind::AutoModeOff
        | ActivityKind::AutoModeTripped
        | ActivityKind::AutoModeLapsed
        | ActivityKind::AutoPosted
        | ActivityKind::AutoSkippedOwnPr
        | ActivityKind::RefusedAction
        | ActivityKind::Status
        | ActivityKind::AddedWatch => None,
    }
}
