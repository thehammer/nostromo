//! Daemon-side registry for decision-modal requests (W6: curated-views
//! decision modals).
//!
//! `DecisionRegistry` is the single shared source of truth for
//! `nostromo.ask_decision` (which creates requests and blocks on their
//! answer) and the IPC server (which routes `ClientMsg::DecisionAnswer` and
//! tracks which connected clients count as operators). Every method here is a pure,
//! synchronous state transition — no socket, no `.await` — which is what
//! makes the FIFO/answer-once/timeout/cancel behaviour unit-testable without
//! a running daemon.
//!
//! ## Invariants
//!
//! - **At most one outstanding request per tag on the wire.** A second
//!   `submit()` for a tag that already has an active request queues FIFO
//!   instead of broadcasting; it's promoted to active (and broadcast) only
//!   once the active one resolves.
//! - **Answer-once.** `answer()`/`timeout_request()` both funnel through
//!   [`resolve_active`], which removes the entry from `active` and records
//!   its id in `resolved` before firing the oneshot — so a second resolution
//!   attempt for the same id is recognisably `AlreadyAnswered`, not a silent
//!   no-op or a second delivery to the original waiter.
//! - **A request id is never reused.** [`DecisionRegistry::submit`] mints a
//!   fresh [`Uuid::new_v4`] every call.
//!
//! ## Hudson
//!
//! The first two invariants, and the rule that only an offered choice is an
//! answer, are [`hudson_core::ask`]'s: it holds which request is open on each
//! tag, what waits behind it and what has already resolved. This file is the
//! edge. It mints the id, builds and stamps the `ServerMsg` each request is
//! shown as, keeps the `oneshot` each asker waits on, announces every
//! resolution, and holds what Hudson has no part in: which connections are
//! operators, and their presence.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;

use chrono::{DateTime, Utc};

use crate::ipc::act::decide::{
    decision_card_digest, stays_on_host, DecisionFacts, DeviceDecide, DeviceDecideResult,
};
use crate::ipc::protocol::{DecisionChoice, DecisionResolution, DeviceDecisionAnswer, ServerMsg};
use crate::push::wire::{AgentClass, Presence};

/// How long a decision's ending is remembered, to tell a late device who won.
pub const ENDINGS_TTL: Duration = Duration::from_secs(10 * 60);
/// The most endings remembered.
pub const ENDINGS_CAP: usize = 256;
/// How far before a decision was shown a device's signature may be dated.
pub const SIGNED_BEFORE_SHOWN_SKEW_MS: u64 = 10_000;

/// Whether devices on this Mac may answer decisions on a focus: the switch is on,
/// and the focus is neither sensitive nor protected. Installed by the daemon that
/// has the rest of the gate.
pub type DeviceGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;
type MonoClock = Arc<dyn Fn() -> Instant + Send + Sync>;
type WallClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// How one decision ended, and who ended it.
#[derive(Debug, Clone)]
struct Ending {
    tag: String,
    resolution: DecisionResolution,
    choice: Option<String>,
    /// The device's name; `None`: the Mac itself, or nobody (a timeout).
    by: Option<String>,
    at: Instant,
}

/// What the originating daemon knows about a decision besides its prompt (W13):
/// closed-vocabulary facts for the push engine. Never the agent's own name.
#[derive(Debug, Clone, Default)]
pub struct DecisionMeta {
    /// When the asker stops waiting; `None` means no timeout.
    pub deadline: Option<DateTime<Utc>>,
    pub agent_class: Option<AgentClass>,
    /// The focus's project repository name and its `github.com` owner.
    pub repo: Option<String>,
    pub repo_owner: Option<String>,
}

// ── outcomes ──────────────────────────────────────────────────────────────────

/// How a decision request was ultimately resolved: Hudson's
/// [`hudson_core::ask::Outcome`]. Delivered exactly once through the
/// `oneshot::Receiver` [`DecisionRegistry::submit`] hands back.
///
/// `Answered(id)`: the operator picked this choice id. `Dismissed`: the
/// operator dismissed the modal without choosing. `TimedOut`: nobody answered
/// within the caller's timeout. `Cancelled`: the owning session died while
/// the request was outstanding.
pub use hudson_core::ask::Outcome as DecisionOutcome;

/// Result of [`DecisionRegistry::answer`].
#[derive(Debug)]
pub enum AnswerOutcome {
    /// The active request was resolved. `promoted` is the next queued
    /// request for the same tag, if any — the caller must broadcast it.
    Answered { promoted: Option<Box<ServerMsg>> },
    /// `request_id` was issued by this registry but has already been
    /// resolved (answered, dismissed, timed out, or cancelled). The original
    /// resolution stands; this second attempt is not forwarded to anyone.
    AlreadyAnswered,
    /// `request_id` was never issued by this registry.
    UnknownRequest,
    /// `choice_id` is not one of the choices the request offered. The request
    /// stays active and unresolved: the answer never reaches the asking agent,
    /// so free text cannot be smuggled to it through `decision_answer`.
    UnknownChoice,
}

// ── registry ──────────────────────────────────────────────────────────────────

/// Shared decision-modal registry. See the module doc for the invariants
/// every method here upholds.
///
/// Cheap to construct (`HashMap`/`HashSet`/`VecDeque`, all empty); the daemon
/// wraps one instance in `Arc<Mutex<..>>` and hands clones of the `Arc` to
/// both `Server::bind` and `DaemonMcpBackend`.
#[derive(Default)]
pub struct DecisionRegistry {
    /// Which request is active (broadcast) on each tag, which wait FIFO behind
    /// it, and the ids of every request ever resolved: Hudson's bookkeeping.
    /// Each request holds the `ServerMsg::DecisionRequest` it is shown as; an
    /// active one's is kept as broadcast, so a change of presence can re-send
    /// it. The set of resolved ids is not bounded: decisions are rare,
    /// operator-paced events (not a firehose like activity events).
    asks: hudson_core::ask::Asks<ServerMsg>,
    /// The asker waiting on each unresolved request, by `request_id`.
    replies: HashMap<String, oneshot::Sender<DecisionOutcome>>,
    /// Connection keys of the verified Nostromo Mac app (the only peer whose
    /// answer is accepted) that declared themselves operators — either by
    /// naming `Topic::Decision` explicitly in their `Subscribe` topics, or by
    /// setting `renders_decisions: true` on that frame. See
    /// [`Self::has_operator`].
    operators: HashSet<String>,
    /// Ids of active requests whose answer-time refusal was already logged
    /// (see [`Self::first_refusal`]). Same growth argument as `resolved`.
    refusals_logged: HashSet<String>,
    /// What each connected operator app last said about the operator (W13,
    /// S7a), by connection key. Dropped with the connection.
    presence: HashMap<String, Presence>,
    /// The combined presence the last time it was computed, to tell a change.
    last_presence: Option<Presence>,
    /// Wired by [`DecisionRegistry::configure_broadcast`] so every resolution
    /// path can announce a [`ServerMsg::DecisionResolved`] notice — the fix
    /// for the multi-window decision-sheet bug: every presenting window (not
    /// just the one the operator actually used) needs to learn a request is
    /// done. `None` in tests / any context that never wires a sender; every
    /// notification method below treats that as a pure no-op, never a panic.
    broadcast: Option<broadcast::Sender<ServerMsg>>,
    /// Whether devices may answer on a focus (see [`DeviceGate`]); `None`: no.
    device_gate: Option<DeviceGate>,
    /// How each recent decision ended, by request id (kept [`ENDINGS_TTL`],
    /// at most [`ENDINGS_CAP`]), oldest first in `ending_order`.
    endings: HashMap<String, Ending>,
    ending_order: VecDeque<String>,
    /// When (wall-clock ms) each active request was shown, by request id.
    shown_ms: HashMap<String, i64>,
    mono: Option<MonoClock>,
    wall: Option<WallClock>,
}

impl DecisionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wire the broadcast sender every resolution path announces
    /// `ServerMsg::DecisionResolved` through. Mirrors the existing
    /// `SessionManager::configure_decisions` pattern — a plain setter called
    /// once, right after the sender exists (`Server::bind` has to run
    /// first), not a constructor argument.
    pub fn configure_broadcast(&mut self, tx: broadcast::Sender<ServerMsg>) {
        self.broadcast = Some(tx);
    }

    /// Install the gate devices' answers and the facts stamped on a decision use.
    pub fn configure_device_gate(&mut self, gate: DeviceGate) {
        self.device_gate = Some(gate);
    }

    /// The installed gate, if any (a handle to call after the lock is released
    /// is not safe: callers use it under the registry's lock, see
    /// [`Self::answer_from_device_if`]).
    pub fn device_gate(&self) -> Option<DeviceGate> {
        self.device_gate.clone()
    }

    /// Use these clocks (tests inject theirs): monotonic, and wall-clock ms.
    pub fn configure_clocks(
        &mut self,
        mono: Arc<dyn Fn() -> Instant + Send + Sync>,
        wall_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) {
        self.mono = Some(mono);
        self.wall = Some(wall_ms);
    }

    fn now(&self) -> Instant {
        self.mono.as_ref().map_or_else(Instant::now, |f| f())
    }

    fn wall_ms(&self) -> i64 {
        self.wall
            .as_ref()
            .map_or_else(|| Utc::now().timestamp_millis(), |f| f())
    }

    /// Whether this is the first refused answer for `request_id` while it is
    /// still pending (a refusal never resolves it, so the asking agent keeps
    /// waiting until its own timeout). False for later refusals and for ids
    /// that are not active, so the daemon can log the reason once per decision.
    pub fn first_refusal(&mut self, request_id: &str) -> bool {
        self.asks.is_open(request_id) && self.refusals_logged.insert(request_id.to_string())
    }

    // ── submission ────────────────────────────────────────────────────────────

    /// Submit a new decision request for `tag`.
    ///
    /// Returns the fresh `request_id`, a receiver that resolves exactly once,
    /// and either `Some(ServerMsg::DecisionRequest)` — this request became
    /// `tag`'s active one and the caller must broadcast it immediately — or
    /// `None` — `tag` already had an active request, so this one was queued
    /// FIFO and must not be broadcast yet.
    pub fn submit(
        &mut self,
        tag: String,
        prompt: String,
        detail: Option<String>,
        choices: Vec<DecisionChoice>,
        context_pane_id: Option<String>,
    ) -> (
        String,
        oneshot::Receiver<DecisionOutcome>,
        Option<ServerMsg>,
    ) {
        self.submit_with(
            tag,
            prompt,
            detail,
            choices,
            context_pane_id,
            DecisionMeta::default(),
        )
    }

    /// [`Self::submit`] with the closed-vocabulary facts the push engine needs.
    pub fn submit_with(
        &mut self,
        tag: String,
        prompt: String,
        detail: Option<String>,
        choices: Vec<DecisionChoice>,
        context_pane_id: Option<String>,
        meta: DecisionMeta,
    ) -> (
        String,
        oneshot::Receiver<DecisionOutcome>,
        Option<ServerMsg>,
    ) {
        let request_id = Uuid::new_v4().to_string();
        let (reply, rx) = oneshot::channel();
        let choice_ids = choices.iter().map(|c| c.id.clone()).collect();
        let msg = ServerMsg::DecisionRequest {
            tag: tag.clone(),
            request_id: request_id.clone(),
            prompt,
            detail,
            choices,
            context_pane_id,
            host: None,
            deadline: meta.deadline.map(to_whole_millis),
            agent_class: meta.agent_class,
            operator_presence: None,
            repo: meta.repo,
            repo_owner: meta.repo_owner,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        };

        // A request that waits is held as built and stamped when it is
        // promoted; one that is active at once is stamped now.
        let active_now = self.asks.open_id(&tag).is_none();
        let msg = if active_now { self.stamped(msg) } else { msg };
        if active_now {
            self.shown_ms.insert(request_id.clone(), self.wall_ms());
        }
        self.replies.insert(request_id.clone(), reply);
        self.asks.submit(&request_id, &tag, choice_ids, msg.clone());
        (request_id, rx, active_now.then_some(msg))
    }

    // ── resolution ────────────────────────────────────────────────────────────

    /// Resolve the active request `request_id` with the operator's answer.
    /// `choice_id: None` means dismissed without choosing. A `Some` id must be
    /// one the request offered (exact match), whoever is asking: the id is
    /// handed to the agent as a trusted tool result, so an unknown one is
    /// rejected with [`AnswerOutcome::UnknownChoice`] and the request stays open.
    pub fn answer(&mut self, request_id: &str, choice_id: Option<String>) -> AnswerOutcome {
        use hudson_core::ask::Answered;
        match self.asks.answer(request_id, choice_id.as_deref()) {
            Answered::Resolved { resolution, next } => {
                self.deliver(resolution, None);
                AnswerOutcome::Answered {
                    promoted: self.promoted(next).map(Box::new),
                }
            }
            Answered::AlreadyResolved => AnswerOutcome::AlreadyAnswered,
            Answered::Unknown => AnswerOutcome::UnknownRequest,
            Answered::UnknownChoice => AnswerOutcome::UnknownChoice,
        }
    }

    /// Called by the MCP tool handler once its own `tokio::time::timeout`
    /// wrapping the oneshot elapses. Returns the next queued request for the
    /// same tag, promoted to active, if any — the caller must broadcast it.
    ///
    /// A no-op (`None`) if `request_id` is no longer active — the real answer
    /// arrived in the small window between the timeout firing and this call.
    pub fn timeout_request(&mut self, request_id: &str) -> Option<ServerMsg> {
        let (resolution, next) = self.asks.time_out(request_id)?;
        self.deliver(resolution, None);
        self.promoted(next)
    }

    /// Withdraw `request_id` because nobody is waiting for it any more (its
    /// asker timed out or went away): resolve it as timed out, whether it is
    /// the tag's active request or still queued behind one (which
    /// [`Self::timeout_request`] leaves alone). Returns the next queued
    /// request for the same tag, promoted to active, if any — the caller must
    /// broadcast it. A no-op (`None`) if `request_id` is already resolved.
    pub fn withdraw(&mut self, request_id: &str) -> Option<ServerMsg> {
        let (resolution, next) = self.asks.withdraw(request_id)?;
        self.deliver(resolution, None);
        self.promoted(next)
    }

    /// The owning session for `tag` died. Every request for that tag — the
    /// active one and everything queued behind it — resolves as
    /// [`DecisionOutcome::Cancelled`]. No promotion/broadcast happens: the
    /// tag's queue is drained entirely, not advanced.
    pub fn cancel_tag(&mut self, tag: &str) {
        for resolution in self.asks.cancel_surface(tag) {
            self.deliver(resolution, None);
        }
    }

    /// A device's signed answer to the open request `d.request_id`. Decided
    /// atomically, under the lock the caller holds, from the stored request
    /// itself, in order: no open request (the endings ring says who won, or that
    /// it timed out, else `NotPending`); a request of another focus; a digest that
    /// differs from the stored request's; a request that stays on the Mac; a
    /// choice that was not offered (the request stays open); a signature dated
    /// before the request was shown; then the existing answer path resolves it,
    /// so promotion and broadcast behave as for the Mac's own answer.
    pub fn answer_from_device(&mut self, d: &DeviceDecide<'_>) -> DeviceDecideResult {
        self.answer_from_device_if(d, &|_| true)
    }

    /// [`Self::answer_from_device`] that asks `still_open` (with the request's
    /// own focus) once more under this registry's lock, just before it applies
    /// the answer: the gate the executor judged a moment ago may have closed
    /// since (the switch turned off, the focus marked). `false` is
    /// `FocusClosed` and the request stays open. `still_open` must never take
    /// the session manager's lock.
    pub fn answer_from_device_if(
        &mut self,
        d: &DeviceDecide<'_>,
        still_open: &dyn Fn(&str) -> bool,
    ) -> DeviceDecideResult {
        let Some(stored) = self.asks.open_request_mut(d.request_id).cloned() else {
            return self.ended(d.tag, d.request_id);
        };
        let ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            deadline,
            ..
        } = &stored
        else {
            return DeviceDecideResult::NotPending;
        };
        if tag != d.tag {
            return DeviceDecideResult::WrongTag;
        }
        let digest = decision_card_digest(
            request_id,
            deadline.map(|t| t.timestamp_millis()),
            prompt,
            detail.as_deref(),
            choices,
        );
        if digest != d.card_digest {
            return DeviceDecideResult::RequestChanged;
        }
        if stays_on_host(prompt, detail.as_deref(), choices).is_some() {
            return DeviceDecideResult::NotAnswerable;
        }
        let choice = match d.answer {
            DeviceDecisionAnswer::Choice { choice_id } => {
                if !choices.iter().any(|c| &c.id == choice_id) {
                    return DeviceDecideResult::Malformed;
                }
                Some(choice_id.as_str())
            }
            DeviceDecisionAnswer::Dismiss => None,
            DeviceDecisionAnswer::Unknown => return DeviceDecideResult::Malformed,
        };
        let shown = self.shown_ms.get(d.request_id).copied().unwrap_or(0).max(0) as u64;
        if d.signed_at_ms.saturating_add(SIGNED_BEFORE_SHOWN_SKEW_MS) < shown {
            return DeviceDecideResult::ClockSkew;
        }
        if !still_open(tag) {
            return DeviceDecideResult::FocusClosed;
        }
        use hudson_core::ask::Answered;
        match self.asks.answer(d.request_id, choice) {
            Answered::Resolved { resolution, next } => {
                self.deliver(resolution, Some(d.device_name.to_string()));
                // The next queued request is shown now, as it would be after
                // the Mac's own answer; nobody is waiting to broadcast it.
                if let (Some(msg), Some(tx)) = (self.promoted(next), &self.broadcast) {
                    let _ = tx.send(msg);
                }
                DeviceDecideResult::Applied
            }
            Answered::UnknownChoice => DeviceDecideResult::Malformed,
            Answered::AlreadyResolved | Answered::Unknown => self.ended(d.tag, d.request_id),
        }
    }

    /// What the endings ring says of a request that is not open.
    fn ended(&mut self, tag: &str, request_id: &str) -> DeviceDecideResult {
        self.prune_endings();
        match self.endings.get(request_id).filter(|e| e.tag == tag) {
            Some(e) => match e.resolution {
                DecisionResolution::Answered | DecisionResolution::Dismissed => {
                    DeviceDecideResult::AnsweredElsewhere {
                        by: e.by.clone(),
                        choice: e.choice.clone(),
                    }
                }
                DecisionResolution::Timeout => DeviceDecideResult::TimedOut,
                DecisionResolution::Cancelled => DeviceDecideResult::NotPending,
            },
            None => DeviceDecideResult::NotPending,
        }
    }

    fn prune_endings(&mut self) {
        let now = self.now();
        while let Some(id) = self.ending_order.front() {
            let expired = self
                .endings
                .get(id)
                .is_none_or(|e| now.saturating_duration_since(e.at) >= ENDINGS_TTL);
            if !expired && self.ending_order.len() <= ENDINGS_CAP {
                break;
            }
            if let Some(id) = self.ending_order.pop_front() {
                self.endings.remove(&id);
            }
        }
    }

    fn record_ending(&mut self, resolution: &hudson_core::ask::Resolution, by: Option<String>) {
        let (how, choice) = outcome_parts(&resolution.outcome);
        let at = self.now();
        self.endings.insert(
            resolution.id.clone(),
            Ending {
                tag: resolution.surface.clone(),
                resolution: how,
                choice,
                by,
                at,
            },
        );
        self.ending_order.push_back(resolution.id.clone());
        self.prune_endings();
    }

    /// What the host knows of `tag`'s open decision for the one rule on who may
    /// answer it ([`crate::ipc::act::decide::device_may_answer_decision`]): the
    /// gate's word on the focus and the content's, from the stored request.
    pub fn facts_for(&mut self, tag: &str) -> DecisionFacts {
        let may_answer = self.device_gate.as_ref().is_some_and(|g| g(tag));
        let stays = self
            .asks
            .open_id(tag)
            .map(str::to_string)
            .and_then(|id| self.asks.open_request_mut(&id).map(|m| content_stay(m)))
            .flatten();
        DecisionFacts {
            may_answer,
            stays_on_host: stays,
        }
    }

    /// Every active request with its facts judged again (the switch changed):
    /// the frames to broadcast.
    pub fn restamp_active(&mut self) -> Vec<ServerMsg> {
        let gate = self.device_gate.clone();
        self.asks
            .open_requests_mut()
            .map(|msg| {
                stamp_facts(msg, gate.as_ref());
                msg.clone()
            })
            .collect()
    }

    /// One request's end: announce it, then tell whoever was waiting. The
    /// announcement goes first so a client never learns the answer after the
    /// agent has already acted on it.
    fn deliver(&mut self, resolution: hudson_core::ask::Resolution, by: Option<String>) {
        self.shown_ms.remove(&resolution.id);
        self.record_ending(&resolution, by.clone());
        self.notify_resolved(&resolution.surface, &resolution.id, &resolution.outcome, by);
        if let Some(reply) = self.replies.remove(&resolution.id) {
            let _ = reply.send(resolution.outcome);
        }
    }

    /// A request Hudson just promoted to active: stamp it with the presence
    /// as it stands, keep it as broadcast, and hand it to the caller to send.
    fn promoted(&mut self, next: Option<hudson_core::ask::Opened<ServerMsg>>) -> Option<ServerMsg> {
        let next = next?;
        let msg = self.stamped(next.request);
        self.shown_ms.insert(next.id.clone(), self.wall_ms());
        if let Some(held) = self.asks.open_request_mut(&next.id) {
            *held = msg.clone();
        }
        Some(msg)
    }

    /// Broadcast a `ServerMsg::DecisionResolved` for `request_id`, if a
    /// sender has been wired via [`Self::configure_broadcast`]. A no-op
    /// (never a panic) when unconfigured — every existing caller in this
    /// module's test suite that never calls `configure_broadcast` must keep
    /// working exactly as before. `choice_id` is populated only for
    /// `DecisionOutcome::Answered`, matching `DecisionResolved`'s wire
    /// convention.
    fn notify_resolved(
        &self,
        tag: &str,
        request_id: &str,
        outcome: &DecisionOutcome,
        by_device: Option<String>,
    ) {
        let Some(tx) = &self.broadcast else { return };
        let (resolution, choice_id) = outcome_parts(outcome);
        let _ = tx.send(ServerMsg::DecisionResolved {
            tag: tag.to_string(),
            request_id: request_id.to_string(),
            resolution,
            choice_id,
            host: None,
            by_device,
        });
    }

    // ── operator subscription ──────────────────────────────────────────────

    /// True iff the verified Mac app is connected and renders decisions (see
    /// [`Self::operators`]). `nostromo.ask_decision` checks this before
    /// submitting anything — an agent blocking on a closed GUI is a worse
    /// failure than an immediate refusal.
    pub fn has_operator(&self) -> bool {
        !self.operators.is_empty()
    }

    /// Is there someone who can answer a decision request on a focus that is
    /// `sensitive` (or not)? Only the verified Mac app can answer, and it is
    /// sent every focus's requests, so the answer is the same for both. (A
    /// network peer used to count for ordinary focuses; it can't answer, so it
    /// no longer does.)
    pub fn has_operator_for(&self, _sensitive: bool) -> bool {
        self.has_operator()
    }

    /// Register a connection of the verified Mac app that renders decisions.
    pub fn add_operator(&mut self, conn_key: &str) {
        self.operators.insert(conn_key.to_string());
    }

    pub fn remove_operator(&mut self, conn_key: &str) {
        self.operators.remove(conn_key);
    }

    // ── operator presence (W13, S7a) ─────────────────────────────────────────

    /// Record what the verified Mac app on `conn_key` says about the operator.
    /// Returns the open decisions to re-broadcast if the combined state just
    /// became `away` (the push engine sends such a decision at once).
    pub fn set_presence(&mut self, conn_key: &str, state: Presence) -> Vec<ServerMsg> {
        self.presence.insert(conn_key.to_string(), state);
        self.presence_frames()
    }

    /// Forget a closed connection's presence; see [`Self::set_presence`].
    pub fn drop_presence(&mut self, conn_key: &str) -> Vec<ServerMsg> {
        self.presence.remove(conn_key);
        self.presence_frames()
    }

    /// The combined presence: `away` only if every connected app that renders
    /// decisions has reported `away`, `active` if any reports `active`, and
    /// `None` when no app has reported or one has not yet (an app older than
    /// the reporter, or one that just connected).
    pub fn combined_presence(&self) -> Option<Presence> {
        let reports: Vec<Presence> = self
            .operators
            .iter()
            .filter_map(|conn| self.presence.get(conn).copied())
            .collect();
        if reports.contains(&Presence::Active) {
            Some(Presence::Active)
        } else if !reports.is_empty() && reports.len() == self.operators.len() {
            Some(Presence::Away)
        } else {
            None
        }
    }

    /// Recompute the combined presence; the frames to re-broadcast when it
    /// changed to `away` (each active request, with the new value).
    pub fn presence_frames(&mut self) -> Vec<ServerMsg> {
        let now = self.combined_presence();
        let was = std::mem::replace(&mut self.last_presence, now);
        if now != Some(Presence::Away) || was == now {
            return Vec::new();
        }
        self.asks
            .open_requests_mut()
            .map(|msg| {
                *msg = stamp_presence(msg.clone(), now);
                msg.clone()
            })
            .collect()
    }

    /// A request about to be broadcast, with the presence as it stands.
    fn stamped(&self, msg: ServerMsg) -> ServerMsg {
        let mut msg = stamp_presence(msg, self.combined_presence());
        stamp_facts(&mut msg, self.device_gate.as_ref());
        msg
    }

    // ── test/diagnostic visibility ────────────────────────────────────────────

    /// The focus tag an active request belongs to, if `request_id` is active.
    pub fn tag_of_active(&self, request_id: &str) -> Option<String> {
        self.asks.surface_of_open(request_id).map(str::to_string)
    }

    /// The active request id for `tag`, if any.
    pub fn active_request_id(&self, tag: &str) -> Option<String> {
        self.asks.open_id(tag).map(str::to_string)
    }

    /// How many requests are currently queued (not yet broadcast) for `tag`.
    pub fn queued_count(&self, tag: &str) -> usize {
        self.asks.waiting_count(tag)
    }
}

/// How an outcome is told on the wire, and the choice id an answer carries.
/// A deadline cut to whole milliseconds. The wire carries exactly `.mmmZ` and the
/// card digest hashes the same millisecond value, so a phone that reads the
/// string back derives the digest the host holds.
fn to_whole_millis(t: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(t.timestamp_millis()).unwrap_or(t)
}

fn outcome_parts(outcome: &DecisionOutcome) -> (DecisionResolution, Option<String>) {
    match outcome {
        DecisionOutcome::Answered(id) => (DecisionResolution::Answered, Some(id.clone())),
        DecisionOutcome::Dismissed => (DecisionResolution::Dismissed, None),
        DecisionOutcome::TimedOut => (DecisionResolution::Timeout, None),
        DecisionOutcome::Cancelled => (DecisionResolution::Cancelled, None),
    }
}

/// Why the content of a `DecisionRequest` keeps it on the Mac, if it does.
fn content_stay(msg: &ServerMsg) -> Option<crate::ipc::protocol::DecisionStay> {
    let ServerMsg::DecisionRequest {
        prompt,
        detail,
        choices,
        ..
    } = msg
    else {
        return None;
    };
    stays_on_host(prompt, detail.as_deref(), choices)
}

/// Stamp the host's facts on a `DecisionRequest`: why it stays on the Mac, and
/// whether devices may answer it (the gate allows the focus and nothing in the
/// content keeps it). `you_may_answer` is the primary's alone: cleared here.
fn stamp_facts(msg: &mut ServerMsg, gate: Option<&DeviceGate>) {
    let stays = content_stay(msg);
    if let ServerMsg::DecisionRequest {
        tag,
        devices_may_answer,
        stays_on_host,
        you_may_answer,
        ..
    } = msg
    {
        *stays_on_host = stays;
        *devices_may_answer = stays.is_none() && gate.is_some_and(|g| g(tag));
        *you_may_answer = false;
    }
}

fn stamp_presence(mut msg: ServerMsg, now: Option<Presence>) -> ServerMsg {
    if let ServerMsg::DecisionRequest {
        operator_presence, ..
    } = &mut msg
    {
        *operator_presence = now;
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol::{DecisionChoice, DecisionResolution, ServerMsg};
    use std::time::Duration;
    use tokio::sync::{broadcast, oneshot};

    // ── test helpers ──────────────────────────────────────────────────────────

    /// The standard two-choice set most tests below don't care about beyond
    /// identity (approve/reject).
    fn sample_choices() -> Vec<DecisionChoice> {
        vec![
            DecisionChoice {
                id: "approve".into(),
                label: "Approve".into(),
                detail: None,
                is_default: false,
            },
            DecisionChoice {
                id: "reject".into(),
                label: "Reject".into(),
                detail: None,
                is_default: false,
            },
        ]
    }

    /// Submit a request for `tag`/`prompt` with the standard choice set and no
    /// detail/context pane — the common case.
    fn submit_simple(
        registry: &mut DecisionRegistry,
        tag: &str,
        prompt: &str,
    ) -> (
        String,
        oneshot::Receiver<DecisionOutcome>,
        Option<ServerMsg>,
    ) {
        registry.submit(
            tag.to_string(),
            prompt.to_string(),
            None,
            sample_choices(),
            None,
        )
    }

    /// Unwrap a `ServerMsg::DecisionRequest`'s `(tag, request_id, prompt)`,
    /// panicking (with `context`) on every other variant.
    fn as_decision_request<'a>(msg: &'a ServerMsg, context: &str) -> (&'a str, &'a str, &'a str) {
        match msg {
            ServerMsg::DecisionRequest {
                tag,
                request_id,
                prompt,
                ..
            } => (tag.as_str(), request_id.as_str(), prompt.as_str()),
            _ => panic!("{context}: expected ServerMsg::DecisionRequest, got a different variant"),
        }
    }

    /// Extract the promoted `ServerMsg::DecisionRequest` from an `Answered`
    /// outcome, panicking (with `context`) on every other shape.
    fn expect_promoted(outcome: AnswerOutcome, context: &str) -> ServerMsg {
        match outcome {
            AnswerOutcome::Answered {
                promoted: Some(msg),
            } => *msg,
            AnswerOutcome::Answered { promoted: None } => {
                panic!("{context}: expected a promoted request, got Answered {{ promoted: None }}")
            }
            AnswerOutcome::AlreadyAnswered => {
                panic!("{context}: expected Answered, got AlreadyAnswered")
            }
            AnswerOutcome::UnknownRequest => {
                panic!("{context}: expected Answered, got UnknownRequest")
            }
            AnswerOutcome::UnknownChoice => {
                panic!("{context}: expected Answered, got UnknownChoice")
            }
        }
    }

    /// Assert an `Answered` outcome carries no promotion (nothing was queued).
    fn expect_answered_with_no_promotion(outcome: AnswerOutcome, context: &str) {
        match outcome {
            AnswerOutcome::Answered { promoted: None } => {}
            AnswerOutcome::Answered { promoted: Some(_) } => {
                panic!("{context}: expected no promotion, but one was returned")
            }
            AnswerOutcome::AlreadyAnswered => {
                panic!("{context}: expected Answered, got AlreadyAnswered")
            }
            AnswerOutcome::UnknownRequest => {
                panic!("{context}: expected Answered, got UnknownRequest")
            }
            AnswerOutcome::UnknownChoice => {
                panic!("{context}: expected Answered, got UnknownChoice")
            }
        }
    }

    // ── 1. submit: idle tag broadcasts immediately, busy tag queues ─────────────

    #[test]
    fn submit_for_a_fresh_tag_broadcasts_immediately_with_a_fresh_request_id() {
        let mut registry = DecisionRegistry::new();
        let (request_id, _rx, broadcast) = registry.submit(
            "mother".into(),
            "Ship it?".into(),
            Some("careful, this touches prod".into()),
            sample_choices(),
            Some("diff".into()),
        );

        assert!(!request_id.is_empty());
        assert!(
            uuid::Uuid::parse_str(&request_id).is_ok(),
            "request_id must be a UUID string, got {request_id:?}"
        );

        let msg = broadcast.expect("an idle tag's first submit must broadcast immediately");
        match msg {
            ServerMsg::DecisionRequest {
                tag,
                request_id: wire_id,
                prompt,
                detail,
                choices,
                context_pane_id,
                ..
            } => {
                assert_eq!(tag, "mother");
                assert_eq!(wire_id, request_id);
                assert_eq!(prompt, "Ship it?");
                assert_eq!(detail, Some("careful, this touches prod".into()));
                assert_eq!(choices, sample_choices());
                assert_eq!(context_pane_id, Some("diff".into()));
            }
            other => panic!("expected DecisionRequest, got {other:?}"),
        }
    }

    #[test]
    fn a_second_submit_for_the_same_tag_queues_instead_of_broadcasting() {
        let mut registry = DecisionRegistry::new();
        let (first_id, _rx1, first_broadcast) = submit_simple(&mut registry, "mother", "First?");
        assert!(first_broadcast.is_some());

        let (_second_id, _rx2, second_broadcast) =
            submit_simple(&mut registry, "mother", "Second?");
        assert!(
            second_broadcast.is_none(),
            "a second submit while the first is outstanding must not broadcast"
        );

        assert_eq!(registry.queued_count("mother"), 1);
        assert_eq!(registry.active_request_id("mother"), Some(first_id));
    }

    #[test]
    fn two_submits_for_the_same_tag_produce_different_request_ids() {
        let mut registry = DecisionRegistry::new();
        let (first_id, _rx1, _b1) = submit_simple(&mut registry, "mother", "First?");
        let (second_id, _rx2, _b2) = submit_simple(&mut registry, "mother", "Second?");
        assert_ne!(first_id, second_id);
    }

    #[test]
    fn submit_for_a_different_tag_broadcasts_immediately_even_while_another_tag_is_active() {
        let mut registry = DecisionRegistry::new();
        let (_a_id, _rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());

        // A second, unrelated tag must get its own active slot — "at most one
        // per tag" is per-tag, not global.
        let (_b_id, _rx_b, bcast_b) = submit_simple(&mut registry, "teri", "B?");
        assert!(
            bcast_b.is_some(),
            "an idle DIFFERENT tag must broadcast immediately regardless of another tag's state"
        );
    }

    // ── 2. answer: resolution + promotion ────────────────────────────────────────

    #[test]
    fn answering_the_active_request_resolves_the_oneshot_with_answered() {
        let mut registry = DecisionRegistry::new();
        let (id, mut rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let outcome = registry.answer(&id, Some("approve".into()));
        expect_answered_with_no_promotion(outcome, "answering the only outstanding request");

        assert_eq!(
            rx.try_recv(),
            Ok(DecisionOutcome::Answered("approve".into()))
        );
    }

    #[test]
    fn answering_with_no_choice_resolves_the_oneshot_with_dismissed() {
        let mut registry = DecisionRegistry::new();
        let (id, mut rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let outcome = registry.answer(&id, None);
        expect_answered_with_no_promotion(outcome, "dismissing the only outstanding request");

        assert_eq!(
            rx.try_recv(),
            Ok(DecisionOutcome::Dismissed),
            "choice_id: None must resolve to Dismissed, not a default/empty choice"
        );
    }

    #[test]
    fn answering_the_active_request_when_something_is_queued_promotes_it() {
        let mut registry = DecisionRegistry::new();
        let (a_id, _rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (b_id, _rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());

        let outcome = registry.answer(&a_id, Some("approve".into()));
        let promoted = expect_promoted(outcome, "answering A while B is queued");

        let (tag, wire_id, prompt) = as_decision_request(&promoted, "promoted request");
        assert_eq!(tag, "mother");
        assert_eq!(
            wire_id, b_id,
            "the promoted request must be the QUEUED one, not the answered one"
        );
        assert_eq!(prompt, "B?");

        assert_eq!(registry.active_request_id("mother"), Some(b_id));
        assert_eq!(registry.queued_count("mother"), 0);
    }

    #[test]
    fn answering_the_active_request_when_nothing_is_queued_promotes_nothing() {
        let mut registry = DecisionRegistry::new();
        let (id, _rx, _bcast) = submit_simple(&mut registry, "mother", "A?");

        let outcome = registry.answer(&id, Some("approve".into()));
        expect_answered_with_no_promotion(outcome, "answering with nothing queued");

        assert_eq!(registry.active_request_id("mother"), None);
    }

    #[test]
    fn a_second_answer_for_an_already_answered_request_returns_already_answered_and_does_not_disturb_the_original_resolution(
    ) {
        let mut registry = DecisionRegistry::new();
        let (id, mut rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let first = registry.answer(&id, Some("approve".into()));
        expect_answered_with_no_promotion(first, "the first, legitimate answer");

        let second = registry.answer(&id, Some("reject".into()));
        match second {
            AnswerOutcome::AlreadyAnswered => {}
            AnswerOutcome::Answered { .. } => {
                panic!(
                    "a second answer to an already-resolved request must not re-fire as Answered"
                )
            }
            AnswerOutcome::UnknownRequest => {
                panic!(
                    "a known-but-resolved request_id must be AlreadyAnswered, not UnknownRequest"
                )
            }
            AnswerOutcome::UnknownChoice => {
                panic!("a resolved request_id must be AlreadyAnswered, not UnknownChoice")
            }
        }

        // The oneshot must carry the FIRST answer exactly once, unaffected by
        // the rejected second one.
        assert_eq!(
            rx.try_recv(),
            Ok(DecisionOutcome::Answered("approve".into()))
        );
        assert!(
            rx.try_recv().is_err(),
            "the receiver must not carry a second value — it is spent after one resolution"
        );
    }

    #[test]
    fn an_answer_for_a_request_id_that_was_never_issued_returns_unknown_request() {
        let mut registry = DecisionRegistry::new();
        // Establish that the registry is non-empty/functioning, then probe an
        // id that was never handed out by `submit`.
        let (_id, _rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let outcome = registry.answer("not-a-real-request-id", Some("approve".into()));
        match outcome {
            AnswerOutcome::UnknownRequest => {}
            _ => panic!("an unissued request_id must return UnknownRequest"),
        }
    }

    // ── 3. timeout ────────────────────────────────────────────────────────────────

    #[test]
    fn timeout_request_resolves_timed_out_and_promotes_the_next_queued_request() {
        let mut registry = DecisionRegistry::new();
        let (a_id, mut rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (b_id, mut rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());
        assert_eq!(registry.queued_count("mother"), 1);

        let promoted = registry
            .timeout_request(&a_id)
            .expect("timing out the active request must promote the queued one");
        let (tag, wire_id, prompt) = as_decision_request(&promoted, "promoted after timeout");
        assert_eq!(tag, "mother");
        assert_eq!(wire_id, b_id);
        assert_eq!(prompt, "B?");

        assert_eq!(rx_a.try_recv(), Ok(DecisionOutcome::TimedOut));
        assert_eq!(registry.active_request_id("mother"), Some(b_id));
        assert_eq!(registry.queued_count("mother"), 0);

        // B was only broadcast (promoted), not itself resolved.
        assert!(rx_b.try_recv().is_err());
    }

    /// The end-to-end shape the real `nostromo.ask_decision` handler uses: it
    /// awaits the oneshot wrapped in `tokio::time::timeout`, and only calls
    /// `timeout_request()` itself once that wrapper elapses. This test proves
    /// the "elapses when nothing answers" half of that shape under a
    /// paused+advanced clock; `timeout_request` itself is exercised directly
    /// (not via a real timer) in the test above.
    #[tokio::test]
    async fn awaiting_the_oneshot_via_tokio_time_timeout_elapses_when_nothing_answers_before_the_deadline(
    ) {
        tokio::time::pause();
        let mut registry = DecisionRegistry::new();
        let (_id, rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let wait = tokio::time::timeout(Duration::from_secs(30), rx);
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(
            wait.await.is_err(),
            "nothing answered before the deadline — the handler would now call timeout_request()"
        );
    }

    #[test]
    fn timeout_request_for_an_already_answered_request_is_a_no_op() {
        let mut registry = DecisionRegistry::new();
        let (id, mut rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let outcome = registry.answer(&id, Some("approve".into()));
        expect_answered_with_no_promotion(outcome, "answering before the timeout race lands");

        let promoted = registry.timeout_request(&id);
        assert!(
            promoted.is_none(),
            "a timeout racing an already-answered request must be a no-op"
        );

        // The original answer resolution must be untouched by the no-op.
        assert_eq!(
            rx.try_recv(),
            Ok(DecisionOutcome::Answered("approve".into()))
        );
    }

    // ── 4. cancel_tag ───────────────────────────────────────────────────────────────

    #[test]
    fn cancel_tag_resolves_the_active_request_as_cancelled() {
        let mut registry = DecisionRegistry::new();
        let (_id, mut rx, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.cancel_tag("mother");

        assert_eq!(rx.try_recv(), Ok(DecisionOutcome::Cancelled));
    }

    #[test]
    fn cancel_tag_resolves_every_queued_request_too_and_leaves_other_tags_untouched() {
        let mut registry = DecisionRegistry::new();
        let (_a_id, mut rx_a, _) = submit_simple(&mut registry, "mother", "A?");
        let (_b_id, mut rx_b, _) = submit_simple(&mut registry, "mother", "B?");
        let (_c_id, mut rx_c, _) = submit_simple(&mut registry, "mother", "C?");
        assert_eq!(registry.queued_count("mother"), 2);

        let (d_id, mut rx_d, bcast_d) = submit_simple(&mut registry, "teri", "D?");
        assert!(
            bcast_d.is_some(),
            "a different tag must have its own independent active slot"
        );

        registry.cancel_tag("mother");

        assert_eq!(rx_a.try_recv(), Ok(DecisionOutcome::Cancelled));
        assert_eq!(rx_b.try_recv(), Ok(DecisionOutcome::Cancelled));
        assert_eq!(rx_c.try_recv(), Ok(DecisionOutcome::Cancelled));
        assert_eq!(registry.queued_count("mother"), 0);
        assert_eq!(registry.active_request_id("mother"), None);

        // A wholly different tag is completely untouched by the cancellation.
        assert_eq!(registry.active_request_id("teri"), Some(d_id));
        assert!(
            rx_d.try_recv().is_err(),
            "teri's request must still be outstanding after mother's tag is cancelled"
        );
    }

    // ── 5. operator subscription ─────────────────────────────────────────────────

    #[test]
    fn withdrawing_a_queued_request_resolves_it_and_leaves_the_active_one_alone() {
        let mut registry = DecisionRegistry::new();
        let (active_id, mut active_rx, _) = submit_simple(&mut registry, "tag", "first");
        let (queued_id, mut queued_rx, shown) = submit_simple(&mut registry, "tag", "second");
        assert!(shown.is_none(), "the second one is queued");

        // `timeout_request` only knows the active one.
        assert!(registry.timeout_request(&queued_id).is_none());
        assert!(queued_rx.try_recv().is_err(), "still waiting");

        assert!(registry.withdraw(&queued_id).is_none());
        assert_eq!(queued_rx.try_recv().unwrap(), DecisionOutcome::TimedOut);
        assert_eq!(registry.queued_count("tag"), 0);
        assert!(
            active_rx.try_recv().is_err(),
            "the active request is untouched"
        );
        assert_eq!(registry.active_request_id("tag"), Some(active_id));
        // Withdrawn means resolved: a late answer is not forwarded.
        assert!(matches!(
            registry.answer(&queued_id, Some("approve".into())),
            AnswerOutcome::AlreadyAnswered
        ));
    }

    #[test]
    fn withdrawing_the_active_request_promotes_the_next_one() {
        let mut registry = DecisionRegistry::new();
        let (active_id, mut active_rx, _) = submit_simple(&mut registry, "tag", "first");
        let (next_id, _next_rx, _) = submit_simple(&mut registry, "tag", "second");

        let promoted = registry
            .withdraw(&active_id)
            .expect("the next one is shown");

        assert_eq!(active_rx.try_recv().unwrap(), DecisionOutcome::TimedOut);
        assert_eq!(as_decision_request(&promoted, "promoted").1, next_id);
        assert!(registry.withdraw("never-issued").is_none());
    }

    #[test]
    fn has_operator_reflects_operator_add_and_remove() {
        let mut registry = DecisionRegistry::new();
        assert!(!registry.has_operator(), "a fresh registry has no operator");

        registry.add_operator("conn-1");
        assert!(registry.has_operator());

        registry.remove_operator("conn-1");
        assert!(!registry.has_operator());
    }

    #[test]
    fn removing_a_never_added_operator_is_a_noop_and_does_not_affect_a_different_operator() {
        let mut registry = DecisionRegistry::new();
        registry.add_operator("conn-real");

        // Must not panic, and must not disturb the real operator.
        registry.remove_operator("conn-never-added");
        assert!(
            registry.has_operator(),
            "removing an unknown conn_key must not affect an existing operator"
        );

        registry.remove_operator("conn-real");
        assert!(!registry.has_operator());
    }

    // ── 6. FIFO ordering ──────────────────────────────────────────────────────────

    #[test]
    fn fifo_ordering_holds_for_three_or_more_queued_requests() {
        let mut registry = DecisionRegistry::new();
        let (a_id, _rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (_b_id, _rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());
        let (_c_id, _rx_c, bcast_c) = submit_simple(&mut registry, "mother", "C?");
        assert!(bcast_c.is_none());
        let (_d_id, _rx_d, bcast_d) = submit_simple(&mut registry, "mother", "D?");
        assert!(bcast_d.is_none());
        assert_eq!(registry.queued_count("mother"), 3);

        // Answer A → must promote B (the FIRST queued), never C or D.
        let promoted = expect_promoted(
            registry.answer(&a_id, Some("approve".into())),
            "answering A",
        );
        let (_, wire_id, prompt) = as_decision_request(&promoted, "promoted after A");
        assert_eq!(
            prompt, "B?",
            "A's promotion must be B — the first-queued request"
        );
        let b_id = wire_id.to_string();

        // Answer B (using the id straight off the wire message, not a locally
        // cached one) → must promote C.
        let promoted = expect_promoted(
            registry.answer(&b_id, Some("approve".into())),
            "answering B",
        );
        let (_, wire_id, prompt) = as_decision_request(&promoted, "promoted after B");
        assert_eq!(
            prompt, "C?",
            "B's promotion must be C, preserving arrival order"
        );
        let c_id = wire_id.to_string();

        // Answer C → must promote D, the last one queued.
        let promoted = expect_promoted(
            registry.answer(&c_id, Some("approve".into())),
            "answering C",
        );
        let (_, _wire_id, prompt) = as_decision_request(&promoted, "promoted after C");
        assert_eq!(
            prompt, "D?",
            "C's promotion must be D — the last-queued request, in order"
        );

        assert_eq!(registry.queued_count("mother"), 0);
    }

    // ── 7. DecisionResolved notices ──────────────────────────────────────────────
    //
    // These pin the behavior half of the multi-window decision-sheet fix: every
    // path that resolves a request must broadcast exactly one
    // `ServerMsg::DecisionResolved` — so every window's sheet (not just the one
    // the operator actually used) learns the request is done — and paths that
    // do NOT resolve anything (`AlreadyAnswered`/`UnknownRequest`) must
    // broadcast nothing, since a spurious notice from a system-initiated close
    // would read to the agent as an operator dismissal it never made.

    /// Extract a `DecisionResolved`'s `(request_id, resolution, choice_id)`,
    /// panicking (with `context`) on every other variant — mirrors
    /// `as_decision_request`'s role for the request side of the wire.
    fn as_decision_resolved<'a>(
        msg: &'a ServerMsg,
        context: &str,
    ) -> (&'a str, &'a DecisionResolution, Option<&'a str>) {
        match msg {
            ServerMsg::DecisionResolved {
                request_id,
                resolution,
                choice_id,
                ..
            } => (request_id.as_str(), resolution, choice_id.as_deref()),
            other => panic!("{context}: expected ServerMsg::DecisionResolved, got {other:?}"),
        }
    }

    #[test]
    fn answering_with_a_choice_broadcasts_exactly_one_answered_resolved_notice_with_that_choice_id()
    {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.answer(&id, Some("approve".into()));

        let notice = rx
            .try_recv()
            .expect("answer() must broadcast a DecisionResolved notice");
        let (wire_id, resolution, choice_id) = as_decision_resolved(&notice, "answered notice");
        assert_eq!(wire_id, id);
        assert_eq!(resolution, &DecisionResolution::Answered);
        assert_eq!(choice_id, Some("approve"));

        assert!(
            rx.try_recv().is_err(),
            "exactly one notice must be broadcast for an answer, not more"
        );
    }

    #[test]
    fn answering_with_no_choice_broadcasts_exactly_one_dismissed_resolved_notice_with_no_choice_id()
    {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.answer(&id, None);

        let notice = rx
            .try_recv()
            .expect("answer(None) must broadcast a DecisionResolved notice");
        let (wire_id, resolution, choice_id) = as_decision_resolved(&notice, "dismissed notice");
        assert_eq!(wire_id, id);
        assert_eq!(resolution, &DecisionResolution::Dismissed);
        assert_eq!(choice_id, None, "a dismissal must broadcast no choice_id");

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn timeout_request_broadcasts_exactly_one_timeout_resolved_notice_with_no_choice_id() {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.timeout_request(&id);

        let notice = rx
            .try_recv()
            .expect("timeout_request() must broadcast a DecisionResolved notice");
        let (wire_id, resolution, choice_id) = as_decision_resolved(&notice, "timeout notice");
        assert_eq!(wire_id, id);
        assert_eq!(resolution, &DecisionResolution::Timeout);
        assert_eq!(choice_id, None);

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn cancel_tag_broadcasts_one_cancelled_resolved_notice_per_resolved_request_and_none_for_an_unrelated_tag(
    ) {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);

        let (a_id, _rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (b_id, _rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());
        let (c_id, _rx_c, bcast_c) = submit_simple(&mut registry, "mother", "C?");
        assert!(bcast_c.is_none());
        assert_eq!(registry.queued_count("mother"), 2);

        // submit() itself never resolves anything, so nothing should be on
        // the channel yet regardless of how many requests (active or queued)
        // exist so far.
        assert!(
            rx.try_recv().is_err(),
            "submit() alone must never produce a DecisionResolved notice"
        );

        // A wholly different tag's active request must be untouched by
        // cancelling "mother".
        let (teri_id, mut rx_teri, teri_bcast) = submit_simple(&mut registry, "teri", "D?");
        assert!(teri_bcast.is_some());

        registry.cancel_tag("mother");

        let mut resolved_ids = Vec::new();
        for _ in 0..3 {
            let notice = rx.try_recv().expect(
                "cancel_tag must broadcast one notice per resolved request (active + queued)",
            );
            let (wire_id, resolution, _choice_id) =
                as_decision_resolved(&notice, "cancelled notice");
            assert_eq!(resolution, &DecisionResolution::Cancelled);
            resolved_ids.push(wire_id.to_string());
        }
        resolved_ids.sort();
        let mut expected = vec![a_id, b_id, c_id];
        expected.sort();
        assert_eq!(
            resolved_ids, expected,
            "cancel_tag must broadcast a Cancelled notice for the active request AND every queued one"
        );

        assert!(
            rx.try_recv().is_err(),
            "exactly 3 notices for mother's cancellation — no more, no folded/duplicate notices"
        );

        // teri's own, unrelated, still-active request must not have resolved
        // or broadcast anything as a side effect of cancelling "mother".
        assert!(
            rx_teri.try_recv().is_err(),
            "teri's request must still be outstanding after mother's tag is cancelled"
        );
        assert_eq!(registry.active_request_id("teri"), Some(teri_id));
    }

    #[test]
    fn a_second_answer_for_an_already_answered_request_broadcasts_nothing() {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.answer(&id, Some("approve".into()));
        rx.try_recv()
            .expect("the first, legitimate answer must broadcast its own notice");

        let second = registry.answer(&id, Some("reject".into()));
        match second {
            AnswerOutcome::AlreadyAnswered => {}
            other => panic!("expected AlreadyAnswered for a second answer, got {other:?}"),
        }

        assert!(
            rx.try_recv().is_err(),
            "a rejected second answer must not broadcast a second, contradictory notice"
        );
    }

    #[test]
    fn answering_a_never_issued_request_id_broadcasts_nothing() {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (_id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        let outcome = registry.answer("not-a-real-request-id", Some("approve".into()));
        match outcome {
            AnswerOutcome::UnknownRequest => {}
            other => panic!("expected UnknownRequest, got {other:?}"),
        }

        assert!(
            rx.try_recv().is_err(),
            "an unissued request_id must not broadcast anything"
        );
    }

    #[test]
    fn timeout_request_racing_an_already_answered_request_broadcasts_nothing_beyond_the_original_answer_notice(
    ) {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (id, _rx_outcome, _bcast) = submit_simple(&mut registry, "mother", "Ship it?");

        registry.answer(&id, Some("approve".into()));
        let notice = rx
            .try_recv()
            .expect("the answer must broadcast its own notice");
        let (_, resolution, _) = as_decision_resolved(&notice, "the original answer notice");
        assert_eq!(resolution, &DecisionResolution::Answered);

        let promoted = registry.timeout_request(&id);
        assert!(
            promoted.is_none(),
            "a timeout racing an already-answered request must be a no-op"
        );

        assert!(
            rx.try_recv().is_err(),
            "the losing timeout race must not produce a second notice on top of the original answer's"
        );
    }

    #[test]
    fn answering_while_another_is_queued_produces_both_a_resolved_notice_and_a_distinct_promoted_request(
    ) {
        let mut registry = DecisionRegistry::new();
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(16);
        registry.configure_broadcast(tx);
        let (a_id, _rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (b_id, _rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());

        let outcome = registry.answer(&a_id, Some("approve".into()));
        let promoted = expect_promoted(outcome, "answering A while B is queued");

        // The promoted payload handed back to the caller is B's own
        // DecisionRequest — a distinct message, not the resolved notice.
        let (_, promoted_wire_id, _) = as_decision_request(&promoted, "promoted request");
        assert_eq!(promoted_wire_id, b_id);

        // Exactly one DecisionResolved notice was broadcast on the channel —
        // for A's answer — and it is not folded together with B's promotion.
        let notice = rx
            .try_recv()
            .expect("answering A must broadcast its own DecisionResolved notice");
        let (wire_id, resolution, choice_id) = as_decision_resolved(&notice, "A's resolved notice");
        assert_eq!(wire_id, a_id);
        assert_eq!(resolution, &DecisionResolution::Answered);
        assert_eq!(choice_id, Some("approve"));

        assert!(
            rx.try_recv().is_err(),
            "no second broadcast message (e.g. a folded-in promotion) must appear on the channel"
        );
    }

    #[test]
    fn a_registry_that_never_configures_a_broadcast_sender_still_resolves_requests_normally_with_no_panic(
    ) {
        let mut registry = DecisionRegistry::new();
        let (a_id, mut rx_a, bcast_a) = submit_simple(&mut registry, "mother", "A?");
        assert!(bcast_a.is_some());
        let (_b_id, mut rx_b, bcast_b) = submit_simple(&mut registry, "mother", "B?");
        assert!(bcast_b.is_none());

        // answer() with no broadcast sender configured: must not panic, and
        // must still resolve/promote exactly as it does when configured.
        let outcome = registry.answer(&a_id, Some("approve".into()));
        let promoted = expect_promoted(outcome, "answering with no broadcast sender configured");
        let (_, b_wire_id, _) =
            as_decision_request(&promoted, "promotion with no sender configured");
        assert_eq!(
            rx_a.try_recv(),
            Ok(DecisionOutcome::Answered("approve".into()))
        );

        // timeout_request() with no sender configured: same — no panic, normal
        // resolution.
        let b_id = b_wire_id.to_string();
        let promoted = registry.timeout_request(&b_id);
        assert!(promoted.is_none(), "nothing else was queued behind B");
        assert_eq!(rx_b.try_recv(), Ok(DecisionOutcome::TimedOut));

        // cancel_tag() with no sender configured: same.
        let (_c_id, mut rx_c, _bcast_c) = submit_simple(&mut registry, "teri", "C?");
        registry.cancel_tag("teri");
        assert_eq!(rx_c.try_recv(), Ok(DecisionOutcome::Cancelled));
    }

    // ── operators (AP1) ───────────────────────────────────────────────────────
    //
    // Only a verified operator (the Nostromo Mac app) counts as someone who can
    // answer a decision, for any focus. A client that merely receives decision
    // broadcasts (an agent's script, a network peer) never registers as one.

    #[test]
    fn with_no_operator_nobody_can_receive_a_request_on_any_kind_of_focus() {
        let registry = DecisionRegistry::new();
        assert!(!registry.has_operator());
        assert!(!registry.has_operator_for(false));
        assert!(!registry.has_operator_for(true));
    }

    #[test]
    fn a_verified_operator_counts_for_requests_on_sensitive_and_ordinary_focuses_alike() {
        let mut registry = DecisionRegistry::new();
        registry.add_operator("app-1");
        assert!(registry.has_operator());
        assert!(registry.has_operator_for(false));
        assert!(registry.has_operator_for(true));
    }

    #[test]
    fn removing_the_last_operator_withdraws_it_for_every_kind_of_focus() {
        let mut registry = DecisionRegistry::new();
        registry.add_operator("app-1");
        registry.add_operator("app-2");
        registry.remove_operator("app-1");
        assert!(registry.has_operator_for(false) && registry.has_operator_for(true));

        registry.remove_operator("app-2");
        assert!(!registry.has_operator());
        assert!(!registry.has_operator_for(false));
        assert!(!registry.has_operator_for(true));
    }

    // ── first_refusal: log a refused answer once per pending decision ───────────

    #[test]
    fn the_first_refused_answer_for_a_pending_decision_is_reported_once_and_later_ones_are_not() {
        let mut registry = DecisionRegistry::new();
        let (request_id, _rx, _) = submit_simple(&mut registry, "mother", "Ship it?");
        assert!(registry.first_refusal(&request_id));
        assert!(!registry.first_refusal(&request_id));
        assert!(!registry.first_refusal(&request_id));
    }

    #[test]
    fn each_pending_decision_gets_its_own_first_refusal() {
        let mut registry = DecisionRegistry::new();
        let (a, _rx_a, _) = submit_simple(&mut registry, "mother", "A?");
        let (b, _rx_b, _) = submit_simple(&mut registry, "cody", "B?");
        assert!(registry.first_refusal(&a));
        assert!(
            registry.first_refusal(&b),
            "refusing A's answer must not use up B's"
        );
        assert!(!registry.first_refusal(&a));
        assert!(!registry.first_refusal(&b));
    }

    #[test]
    fn a_refusal_for_an_id_that_was_never_requested_is_not_reported() {
        let mut registry = DecisionRegistry::new();
        assert!(!registry.first_refusal("no-such-request"));
        let (request_id, _rx, _) = submit_simple(&mut registry, "mother", "Ship it?");
        assert!(!registry.first_refusal("no-such-request"));
        assert!(
            registry.first_refusal(&request_id),
            "an unknown id must not disturb a real one"
        );
    }

    #[test]
    fn a_refusal_for_a_decision_that_is_already_resolved_is_not_reported() {
        let mut registry = DecisionRegistry::new();
        let (answered, _rx1, _) = submit_simple(&mut registry, "mother", "Answered?");
        expect_answered_with_no_promotion(
            registry.answer(&answered, Some("approve".into())),
            "answering",
        );
        assert!(!registry.first_refusal(&answered));

        let (timed_out, _rx2, _) = submit_simple(&mut registry, "cody", "Timed out?");
        registry.timeout_request(&timed_out);
        assert!(!registry.first_refusal(&timed_out));

        let (cancelled, _rx3, _) = submit_simple(&mut registry, "perri", "Cancelled?");
        registry.cancel_tag("perri");
        assert!(!registry.first_refusal(&cancelled));
    }

    #[test]
    fn a_decision_still_waiting_in_the_queue_is_not_reported_until_it_is_the_active_one() {
        let mut registry = DecisionRegistry::new();
        let (first, _rx1, _) = submit_simple(&mut registry, "mother", "First?");
        let (second, _rx2, _) = submit_simple(&mut registry, "mother", "Second?");
        assert!(
            !registry.first_refusal(&second),
            "nobody was shown the queued decision, so nothing was refused for it"
        );

        expect_promoted(
            registry.answer(&first, Some("approve".into())),
            "answering the first promotes the second",
        );
        assert!(registry.first_refusal(&second));
    }

    #[test]
    fn a_refused_answer_leaves_the_decision_pending_and_answerable() {
        let mut registry = DecisionRegistry::new();
        let (request_id, mut rx, _) = submit_simple(&mut registry, "mother", "Ship it?");
        assert!(registry.first_refusal(&request_id));
        assert!(
            rx.try_recv().is_err(),
            "reporting a refusal must not resolve the decision"
        );
        expect_answered_with_no_promotion(
            registry.answer(&request_id, Some("approve".into())),
            "a later genuine answer",
        );
        assert!(matches!(rx.try_recv(), Ok(DecisionOutcome::Answered(id)) if id == "approve"));
    }
}

/// What the originating daemon stamps on a decision for the push engine (W13):
/// the deadline, the asking agent's class, the presence of the operator's Mac.
#[cfg(test)]
mod push_tests {
    use super::*;
    use crate::ipc::protocol::DecisionChoice;
    use chrono::TimeZone;
    use tokio::sync::oneshot;

    fn choices() -> Vec<DecisionChoice> {
        ["approve", "reject"]
            .into_iter()
            .map(|id| DecisionChoice {
                id: id.into(),
                label: id.into(),
                detail: None,
                is_default: false,
            })
            .collect()
    }

    fn deadline() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 26, 10, 5, 0).unwrap()
    }

    fn meta() -> DecisionMeta {
        DecisionMeta {
            deadline: Some(deadline()),
            agent_class: Some(AgentClass::Claudia),
            repo: Some("bishop".into()),
            repo_owner: Some("thehammer".into()),
        }
    }

    /// Raise a decision on `tag`: its id, the receiver that keeps it open, and
    /// the frame to broadcast (none if it is queued behind another on the tag).
    fn raise(
        registry: &mut DecisionRegistry,
        tag: &str,
    ) -> (
        String,
        oneshot::Receiver<DecisionOutcome>,
        Option<ServerMsg>,
    ) {
        registry.submit_with(tag.into(), "Which?".into(), None, choices(), None, meta())
    }

    fn presence_of(msg: &ServerMsg) -> Option<Presence> {
        match msg {
            ServerMsg::DecisionRequest {
                operator_presence, ..
            } => *operator_presence,
            other => panic!("not a DecisionRequest: {other:?}"),
        }
    }

    fn request_id_of(msg: &ServerMsg) -> &str {
        match msg {
            ServerMsg::DecisionRequest { request_id, .. } => request_id,
            other => panic!("not a DecisionRequest: {other:?}"),
        }
    }

    // ── the facts on the broadcast ───────────────────────────────────────────

    #[test]
    fn the_broadcast_carries_the_deadline_agent_class_and_repository_facts() {
        let mut r = DecisionRegistry::new();
        let (_id, _rx, msg) = raise(&mut r, "claudia");
        match msg.expect("an active request is broadcast") {
            ServerMsg::DecisionRequest {
                deadline: d,
                agent_class,
                repo,
                repo_owner,
                host,
                ..
            } => {
                assert_eq!(d, Some(deadline()));
                assert_eq!(agent_class, Some(AgentClass::Claudia));
                assert_eq!(repo.as_deref(), Some("bishop"));
                assert_eq!(repo_owner.as_deref(), Some("thehammer"));
                assert_eq!(host, None, "the daemon's own frame");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_plain_submit_leaves_every_new_fact_absent() {
        let mut r = DecisionRegistry::new();
        let (_id, _rx, msg) = r.submit("claudia".into(), "Which?".into(), None, choices(), None);
        match msg.unwrap() {
            ServerMsg::DecisionRequest {
                deadline,
                agent_class,
                operator_presence,
                repo,
                repo_owner,
                ..
            } => {
                assert_eq!(deadline, None);
                assert_eq!(agent_class, None);
                assert_eq!(operator_presence, None);
                assert_eq!(repo, None);
                assert_eq!(repo_owner, None);
            }
            other => panic!("{other:?}"),
        }
    }

    // ── the combined presence ────────────────────────────────────────────────

    #[test]
    fn with_no_app_reporting_the_presence_is_none() {
        let mut r = DecisionRegistry::new();
        assert_eq!(r.combined_presence(), None, "no app at all");
        r.add_operator("a");
        assert_eq!(r.combined_presence(), None, "an app that has not reported");
        let (_id, _rx, msg) = raise(&mut r, "claudia");
        assert_eq!(presence_of(&msg.unwrap()), None);
    }

    #[test]
    fn one_app_that_is_away_makes_the_decision_away() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.set_presence("a", Presence::Away);
        assert_eq!(r.combined_presence(), Some(Presence::Away));
        let (_id, _rx, msg) = raise(&mut r, "claudia");
        assert_eq!(presence_of(&msg.unwrap()), Some(Presence::Away));
    }

    #[test]
    fn one_away_and_one_active_is_active() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.add_operator("b");
        r.set_presence("a", Presence::Away);
        r.set_presence("b", Presence::Active);
        assert_eq!(r.combined_presence(), Some(Presence::Active));
        let (_id, _rx, msg) = raise(&mut r, "claudia");
        assert_eq!(presence_of(&msg.unwrap()), Some(Presence::Active));
    }

    #[test]
    fn an_operator_that_has_not_reported_prevents_away() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.add_operator("b");
        r.set_presence("a", Presence::Away);
        assert_eq!(r.combined_presence(), None, "b has not said");
        r.set_presence("b", Presence::Away);
        assert_eq!(r.combined_presence(), Some(Presence::Away));
    }

    #[test]
    fn a_report_from_a_connection_that_is_not_an_operator_counts_for_nothing() {
        let mut r = DecisionRegistry::new();
        r.set_presence("ghost", Presence::Away);
        assert_eq!(r.combined_presence(), None);
        r.add_operator("a");
        r.set_presence("a", Presence::Active);
        r.set_presence("ghost", Presence::Away);
        assert_eq!(r.combined_presence(), Some(Presence::Active));
    }

    #[test]
    fn the_latest_report_of_an_app_replaces_its_earlier_one() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        for (state, want) in [
            (Presence::Away, Presence::Away),
            (Presence::Active, Presence::Active),
            (Presence::Away, Presence::Away),
        ] {
            r.set_presence("a", state);
            assert_eq!(r.combined_presence(), Some(want));
        }
    }

    // ── re-broadcast on a change to away ─────────────────────────────────────

    #[test]
    fn a_change_to_away_rebroadcasts_each_active_decision_with_presence_set_and_not_again_while_away(
    ) {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        let (first, _rx1, original) = raise(&mut r, "claudia");
        let (second, _rx2, _) = raise(&mut r, "perri");
        let (_queued, _rx3, queued_msg) = raise(&mut r, "claudia");
        assert!(
            queued_msg.is_none(),
            "the third waits behind the first on its tag"
        );

        let frames = r.set_presence("a", Presence::Away);
        let mut ids: Vec<&str> = frames.iter().map(request_id_of).collect();
        ids.sort();
        let mut want = vec![first.as_str(), second.as_str()];
        want.sort();
        assert_eq!(ids, want, "each active decision, and not the queued one");
        assert!(frames
            .iter()
            .all(|f| presence_of(f) == Some(Presence::Away)));

        // A re-broadcast is the same request: only the presence differs.
        let mut a = serde_json::to_value(original.unwrap()).unwrap();
        let mut b =
            serde_json::to_value(frames.iter().find(|f| request_id_of(f) == first).unwrap())
                .unwrap();
        a.as_object_mut().unwrap().remove("operator_presence");
        b.as_object_mut().unwrap().remove("operator_presence");
        assert_eq!(a, b);

        // Still away: nothing more. Active: nothing. Away again: each is re-sent.
        assert!(r.set_presence("a", Presence::Away).is_empty());
        assert!(r.set_presence("a", Presence::Active).is_empty());
        assert_eq!(r.set_presence("a", Presence::Away).len(), 2);
    }

    #[test]
    fn a_decision_resolved_before_the_change_is_not_rebroadcast() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        let (done, _rx1, _) = raise(&mut r, "claudia");
        let (open, _rx2, _) = raise(&mut r, "perri");
        r.answer(&done, Some("approve".into()));
        let frames = r.set_presence("a", Presence::Away);
        assert_eq!(
            frames.iter().map(request_id_of).collect::<Vec<_>>(),
            vec![open.as_str()]
        );
    }

    #[test]
    fn nothing_is_rebroadcast_when_the_change_is_not_to_away_or_nothing_is_open() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        assert!(
            r.set_presence("a", Presence::Away).is_empty(),
            "nothing open"
        );
        assert!(r.set_presence("a", Presence::Active).is_empty());
        let (_id, _rx, _) = raise(&mut r, "claudia");
        assert!(
            r.set_presence("a", Presence::Active).is_empty(),
            "not a change to away"
        );
    }

    #[test]
    fn a_decision_promoted_from_the_queue_while_away_carries_away() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        let (first, _rx1, _) = raise(&mut r, "claudia");
        let (_second, _rx2, queued) = raise(&mut r, "claudia");
        assert!(queued.is_none());
        r.set_presence("a", Presence::Away);
        match r.answer(&first, Some("approve".into())) {
            AnswerOutcome::Answered {
                promoted: Some(msg),
            } => {
                assert_eq!(presence_of(&msg), Some(Presence::Away));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_decision_raised_while_active_says_active() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.set_presence("a", Presence::Active);
        let (_id, _rx, msg) = raise(&mut r, "claudia");
        assert_eq!(presence_of(&msg.unwrap()), Some(Presence::Active));
    }

    #[test]
    fn dropping_the_active_app_leaves_the_remaining_away_app_and_rebroadcasts() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.add_operator("b");
        r.set_presence("a", Presence::Away);
        r.set_presence("b", Presence::Active);
        let (id, _rx, _) = raise(&mut r, "claudia");
        assert_eq!(r.combined_presence(), Some(Presence::Active));
        // What the server does when `b` closes: it stops being an operator, then its report is dropped.
        r.remove_operator("b");
        let frames = r.drop_presence("b");
        assert_eq!(frames.len(), 1);
        assert_eq!(request_id_of(&frames[0]), id);
        assert_eq!(presence_of(&frames[0]), Some(Presence::Away));
        assert_eq!(r.combined_presence(), Some(Presence::Away));
    }

    #[test]
    fn dropping_the_last_app_leaves_none_and_rebroadcasts_nothing() {
        let mut r = DecisionRegistry::new();
        r.add_operator("a");
        r.set_presence("a", Presence::Away);
        let (_id, _rx, _) = raise(&mut r, "claudia");
        r.remove_operator("a");
        assert!(r.drop_presence("a").is_empty());
        assert_eq!(r.combined_presence(), None);
    }

    // ── who counts as an operator is unchanged ───────────────────────────────

    #[test]
    fn has_operator_for_is_not_changed_by_presence() {
        let mut r = DecisionRegistry::new();
        assert!(!r.has_operator_for(false) && !r.has_operator_for(true));
        // A report with no app behind it makes nobody an operator.
        r.set_presence("some-phone-or-script", Presence::Away);
        r.set_presence("some-phone-or-script", Presence::Active);
        assert!(!r.has_operator_for(false) && !r.has_operator_for(true));
        assert!(!r.has_operator());

        r.add_operator("app");
        assert!(r.has_operator_for(false) && r.has_operator_for(true));
        for state in [Presence::Away, Presence::Active, Presence::Away] {
            r.set_presence("app", state);
            assert!(
                r.has_operator_for(false) && r.has_operator_for(true),
                "{state:?}"
            );
        }
        r.remove_operator("app");
        r.drop_presence("app");
        assert!(!r.has_operator_for(false) && !r.has_operator_for(true));
    }
}

/// A device's signed answer to an open decision (`answer_from_device`): the
/// ordered checks, who wins a race, how a decision's ending is remembered, and the
/// facts the registry stamps on what it shows (`docs/device-decisions.md`).
#[cfg(test)]
mod device_answer_tests {
    use super::*;
    use crate::ipc::act::decide::device_may_answer_decision;
    use crate::ipc::devices::DeviceKind;
    use crate::ipc::protocol::DecisionStay;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::Mutex;

    const TAG: &str = "focus-a";
    const PHONE: &str = "Rivera iPhone";
    const IPAD: &str = "Rivera iPad";
    /// When the first request is shown, in wall-clock ms.
    const T0: i64 = 1_800_000_000_000;

    fn choice(id: &str, label: &str) -> DecisionChoice {
        DecisionChoice {
            id: id.into(),
            label: label.into(),
            detail: None,
            is_default: false,
        }
    }

    fn two() -> Vec<DecisionChoice> {
        vec![choice("approve", "Approve"), choice("reject", "Reject")]
    }

    fn many(n: usize) -> Vec<DecisionChoice> {
        (0..n).map(|i| choice(&format!("c{i}"), "Option")).collect()
    }

    fn pick(id: &str) -> DeviceDecisionAnswer {
        DeviceDecisionAnswer::Choice {
            choice_id: id.into(),
        }
    }

    /// Wall-clock and monotonic clocks a test moves by hand.
    #[derive(Clone)]
    struct Clocks {
        wall: Arc<AtomicI64>,
        base: Instant,
        ahead: Arc<Mutex<Duration>>,
    }

    impl Clocks {
        fn advance(&self, by: Duration) {
            *self.ahead.lock().unwrap() += by;
            self.wall.fetch_add(by.as_millis() as i64, Ordering::SeqCst);
        }

        fn wall_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst) as u64
        }
    }

    fn registry() -> (DecisionRegistry, Clocks) {
        let clocks = Clocks {
            wall: Arc::new(AtomicI64::new(T0)),
            base: Instant::now(),
            ahead: Arc::new(Mutex::new(Duration::ZERO)),
        };
        let mut r = DecisionRegistry::new();
        let c = clocks.clone();
        let w = clocks.clone();
        r.configure_clocks(
            Arc::new(move || c.base + *c.ahead.lock().unwrap()),
            Arc::new(move || w.wall.load(Ordering::SeqCst)),
        );
        (r, clocks)
    }

    /// A raised, shown request: its id, the frame as shown, and the asker's end.
    struct Raised {
        id: String,
        msg: ServerMsg,
        rx: oneshot::Receiver<DecisionOutcome>,
    }

    fn raise_with(
        r: &mut DecisionRegistry,
        tag: &str,
        prompt: &str,
        detail: Option<&str>,
        choices: Vec<DecisionChoice>,
        meta: DecisionMeta,
    ) -> Raised {
        let (id, rx, shown) = r.submit_with(
            tag.into(),
            prompt.into(),
            detail.map(str::to_string),
            choices,
            None,
            meta,
        );
        Raised {
            id,
            msg: shown.expect("the request is shown at once"),
            rx,
        }
    }

    fn raise(r: &mut DecisionRegistry, tag: &str, choices: Vec<DecisionChoice>) -> Raised {
        raise_with(r, tag, "Which one?", None, choices, DecisionMeta::default())
    }

    /// The digest of the card as the request frame shows it.
    fn digest_of(msg: &ServerMsg) -> String {
        match msg {
            ServerMsg::DecisionRequest {
                request_id,
                deadline,
                prompt,
                detail,
                choices,
                ..
            } => decision_card_digest(
                request_id,
                deadline.map(|d| d.timestamp_millis()),
                prompt,
                detail.as_deref(),
                choices,
            ),
            other => panic!("not a decision request: {other:?}"),
        }
    }

    /// A device's answer to `req`, signed `signed_at_ms`, naming the card it drew.
    fn answer(
        r: &mut DecisionRegistry,
        tag: &str,
        req: &Raised,
        answer: &DeviceDecisionAnswer,
        signed_at_ms: u64,
        device: &str,
    ) -> DeviceDecideResult {
        r.answer_from_device(&DeviceDecide {
            tag,
            request_id: &req.id,
            card_digest: &digest_of(&req.msg),
            answer,
            signed_at_ms,
            device_name: device,
        })
    }

    /// A device answers `req` now, the way a phone does.
    fn device_answers(
        r: &mut DecisionRegistry,
        clocks: &Clocks,
        req: &Raised,
        answer_: &DeviceDecisionAnswer,
        device: &str,
    ) -> DeviceDecideResult {
        answer(r, TAG, req, answer_, clocks.wall_ms(), device)
    }

    fn drain(rx: &mut broadcast::Receiver<ServerMsg>) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Ok(m) = rx.try_recv() {
            out.push(m);
        }
        out
    }

    /// `(request id, how it ended, the choice, the device)` of a resolved notice.
    fn resolved(m: &ServerMsg) -> (String, DecisionResolution, Option<String>, Option<String>) {
        match m {
            ServerMsg::DecisionResolved {
                request_id,
                resolution,
                choice_id,
                by_device,
                ..
            } => (
                request_id.clone(),
                *resolution,
                choice_id.clone(),
                by_device.clone(),
            ),
            other => panic!("not a resolved notice: {other:?}"),
        }
    }

    fn facts_of(m: &ServerMsg) -> (bool, Option<DecisionStay>, bool) {
        match m {
            ServerMsg::DecisionRequest {
                devices_may_answer,
                stays_on_host,
                you_may_answer,
                ..
            } => (*devices_may_answer, *stays_on_host, *you_may_answer),
            other => panic!("not a decision request: {other:?}"),
        }
    }

    fn still_open(req: &mut Raised) -> bool {
        matches!(req.rx.try_recv(), Err(oneshot::error::TryRecvError::Empty))
    }

    fn elsewhere(by: Option<&str>, choice: Option<&str>) -> DeviceDecideResult {
        DeviceDecideResult::AnsweredElsewhere {
            by: by.map(str::to_string),
            choice: choice.map(str::to_string),
        }
    }

    // ── a request that is not open: the endings ring ─────────────────────────

    #[test]
    fn a_request_that_never_existed_is_not_pending() {
        let (mut r, c) = registry();
        let ghost = Raised {
            id: Uuid::new_v4().to_string(),
            msg: raise(&mut r, "other", two()).msg,
            rx: oneshot::channel().1,
        };
        assert_eq!(
            answer(&mut r, TAG, &ghost, &pick("approve"), c.wall_ms(), PHONE),
            DeviceDecideResult::NotPending
        );
    }

    #[test]
    fn after_the_mac_answers_a_device_is_told_the_mac_won_and_what_it_chose() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let req = raise(&mut r, TAG, two());
        assert!(matches!(
            r.answer(&req.id, Some("reject".into())),
            AnswerOutcome::Answered { .. }
        ));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            elsewhere(None, Some("reject"))
        );
        // The Mac's own answer names no device.
        let notices = drain(&mut rx);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(
            resolved(&notices[0]),
            (
                req.id.clone(),
                DecisionResolution::Answered,
                Some("reject".into()),
                None
            )
        );
    }

    #[test]
    fn after_the_mac_dismisses_a_device_is_told_the_mac_won_with_no_choice() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        r.answer(&req.id, None);
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            elsewhere(None, None)
        );
        assert_eq!(
            device_answers(&mut r, &c, &req, &DeviceDecisionAnswer::Dismiss, PHONE),
            elsewhere(None, None)
        );
    }

    #[test]
    fn after_a_request_times_out_or_is_withdrawn_a_device_is_told_it_timed_out() {
        let (mut r, c) = registry();
        let mut a = raise(&mut r, TAG, two());
        r.timeout_request(&a.id);
        assert!(matches!(a.rx.try_recv(), Ok(DecisionOutcome::TimedOut)));
        assert_eq!(
            device_answers(&mut r, &c, &a, &pick("approve"), PHONE),
            DeviceDecideResult::TimedOut
        );
        let b = raise(&mut r, TAG, two());
        r.withdraw(&b.id);
        assert_eq!(
            device_answers(&mut r, &c, &b, &DeviceDecisionAnswer::Dismiss, PHONE),
            DeviceDecideResult::TimedOut
        );
    }

    #[test]
    fn a_request_cancelled_with_its_session_is_not_pending_to_a_device() {
        let (mut r, c) = registry();
        let active = raise(&mut r, TAG, two());
        let (queued_id, _rx, _) = r.submit(TAG.into(), "Later?".into(), None, two(), None);
        r.cancel_tag(TAG);
        assert_eq!(
            device_answers(&mut r, &c, &active, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending
        );
        let queued = Raised {
            id: queued_id,
            msg: active.msg.clone(),
            rx: oneshot::channel().1,
        };
        assert_eq!(
            device_answers(&mut r, &c, &queued, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending
        );
    }

    #[test]
    fn the_ring_is_for_the_focus_the_request_was_raised_on() {
        // An ended request of another focus is not told to a device that names this one.
        let (mut r, c) = registry();
        let req = raise(&mut r, "focus-b", two());
        r.answer(&req.id, Some("approve".into()));
        assert_eq!(
            answer(&mut r, TAG, &req, &pick("approve"), c.wall_ms(), PHONE),
            DeviceDecideResult::NotPending
        );
        assert_eq!(
            answer(
                &mut r,
                "focus-b",
                &req,
                &pick("approve"),
                c.wall_ms(),
                PHONE
            ),
            elsewhere(None, Some("approve"))
        );
    }

    #[test]
    fn a_request_raised_again_under_a_new_id_leaves_the_old_id_not_pending() {
        // The session was cancelled (as when it ends) and the agent asks again:
        // the new request is answerable and the old id is not.
        let (mut r, c) = registry();
        let old = raise(&mut r, TAG, two());
        r.cancel_tag(TAG);
        let new = raise(&mut r, TAG, two());
        assert_ne!(old.id, new.id);
        assert_eq!(
            device_answers(&mut r, &c, &old, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending
        );
        assert_eq!(
            device_answers(&mut r, &c, &new, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn a_request_still_waiting_in_the_queue_cannot_be_answered_from_a_device() {
        let (mut r, c) = registry();
        let first = raise(&mut r, TAG, two());
        let (id, mut rx, shown) = r.submit(TAG.into(), "Second?".into(), None, two(), None);
        assert!(shown.is_none());
        let queued = Raised {
            id,
            msg: first.msg.clone(),
            rx: oneshot::channel().1,
        };
        assert_eq!(
            device_answers(&mut r, &c, &queued, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending
        );
        assert!(matches!(
            rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }

    // ── an open request: the checks, in order ────────────────────────────────

    #[test]
    fn a_request_of_another_focus_is_wrong_tag_and_stays_open() {
        let (mut r, c) = registry();
        let mut req = raise(&mut r, "focus-b", two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::WrongTag
        );
        assert!(still_open(&mut req));
        assert_eq!(r.active_request_id("focus-b"), Some(req.id.clone()));
        // The focus is judged before the digest: a wrong digest on the wrong focus
        // is still the wrong focus.
        assert_eq!(
            r.answer_from_device(&DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &"A".repeat(43),
                answer: &pick("approve"),
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            }),
            DeviceDecideResult::WrongTag
        );
    }

    // ── the gate, judged again under the lock (`answer_from_device_if`) ──────

    /// `answer_from_device_if` for `req` with `gate`, signed now.
    fn answer_if(
        r: &mut DecisionRegistry,
        c: &Clocks,
        req: &Raised,
        answer_: &DeviceDecisionAnswer,
        gate: &dyn Fn(&str) -> bool,
    ) -> DeviceDecideResult {
        r.answer_from_device_if(
            &DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &digest_of(&req.msg),
                answer: answer_,
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            },
            gate,
        )
    }

    #[test]
    fn a_gate_that_has_closed_is_focus_closed_nothing_applies_and_the_request_stays_open() {
        for answer_ in [pick("approve"), DeviceDecisionAnswer::Dismiss] {
            let (mut r, c) = registry();
            let (tx, mut events) = broadcast::channel(16);
            r.configure_broadcast(tx);
            let mut req = raise(&mut r, TAG, two());
            assert_eq!(
                answer_if(&mut r, &c, &req, &answer_, &|_| false),
                DeviceDecideResult::FocusClosed,
                "{answer_:?}"
            );
            assert!(still_open(&mut req), "{answer_:?}: the asker was not told");
            assert_eq!(r.active_request_id(TAG), Some(req.id.clone()));
            assert!(
                drain(&mut events).is_empty(),
                "{answer_:?}: nothing was announced"
            );

            // The gate opens again: the same request is answered, as if nothing happened.
            assert_eq!(
                answer_if(&mut r, &c, &req, &answer_, &|_| true),
                DeviceDecideResult::Applied,
                "{answer_:?}"
            );
            assert!(!still_open(&mut req));
        }
    }

    #[test]
    fn the_gate_is_asked_with_the_requests_own_focus() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        let asked = Mutex::new(Vec::new());
        let got = answer_if(&mut r, &c, &req, &pick("approve"), &|tag| {
            asked.lock().unwrap().push(tag.to_string());
            true
        });
        assert_eq!(got, DeviceDecideResult::Applied);
        assert_eq!(asked.into_inner().unwrap(), vec![TAG.to_string()]);
    }

    #[test]
    fn every_other_check_comes_before_the_gate_which_is_asked_only_to_apply() {
        let (mut r, c) = registry();
        let mut req = raise(&mut r, TAG, two());
        let never =
            |_: &str| -> bool { panic!("the gate was asked for a request that is refused") };
        // A choice that was not offered; another focus; another card.
        assert_eq!(
            answer_if(&mut r, &c, &req, &pick("nope"), &never),
            DeviceDecideResult::Malformed
        );
        assert_eq!(
            r.answer_from_device_if(
                &DeviceDecide {
                    tag: "focus-b",
                    request_id: &req.id,
                    card_digest: &digest_of(&req.msg),
                    answer: &pick("approve"),
                    signed_at_ms: c.wall_ms(),
                    device_name: PHONE,
                },
                &never
            ),
            DeviceDecideResult::WrongTag
        );
        assert_eq!(
            r.answer_from_device_if(
                &DeviceDecide {
                    tag: TAG,
                    request_id: &req.id,
                    card_digest: &"A".repeat(43),
                    answer: &pick("approve"),
                    signed_at_ms: c.wall_ms(),
                    device_name: PHONE,
                },
                &never
            ),
            DeviceDecideResult::RequestChanged
        );
        // No request open under that id: the ending's own word.
        let unknown = Raised {
            id: "11111111-1111-4111-8111-111111111111".into(),
            msg: req.msg.clone(),
            rx: oneshot::channel().1,
        };
        assert_eq!(
            answer_if(&mut r, &c, &unknown, &pick("approve"), &never),
            DeviceDecideResult::NotPending
        );
        assert!(still_open(&mut req));
    }

    #[test]
    fn answer_from_device_without_a_gate_is_always_open() {
        // The Mac's own path and the tests that have no gate: unchanged.
        let (mut r, c) = registry();
        let mut req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
        assert!(!still_open(&mut req));
    }

    #[test]
    fn a_digest_that_is_not_the_open_requests_is_request_changed_and_it_stays_open() {
        let (mut r, c) = registry();
        let mut req = raise(&mut r, TAG, two());
        // Every way the card can differ from what the Mac holds.
        let other = |prompt: &str, detail: Option<&str>, choices: Vec<DecisionChoice>| {
            decision_card_digest(&req.id, None, prompt, detail, &choices)
        };
        for (what, digest) in [
            ("a digest of nothing", "A".repeat(43)),
            ("another prompt", other("Something else?", None, two())),
            ("a detail added", other("Which one?", Some("more"), two())),
            (
                "a choice dropped",
                other("Which one?", None, two()[..1].to_vec()),
            ),
            (
                "the choices reordered",
                other("Which one?", None, vec![two()[1].clone(), two()[0].clone()]),
            ),
            (
                "another request id",
                decision_card_digest("other-id", None, "Which one?", None, &two()),
            ),
        ] {
            let got = r.answer_from_device(&DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &digest,
                answer: &pick("approve"),
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            });
            assert_eq!(got, DeviceDecideResult::RequestChanged, "{what}");
        }
        assert!(still_open(&mut req));
        // And the genuine card is still taken.
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn a_digest_made_with_the_deadline_the_phone_was_shown_is_taken_and_another_is_not() {
        let (mut r, c) = registry();
        let deadline = chrono::DateTime::from_timestamp_millis(T0 + 300_000).unwrap();
        let req = raise_with(
            &mut r,
            TAG,
            "Which one?",
            None,
            two(),
            DecisionMeta {
                deadline: Some(deadline),
                ..DecisionMeta::default()
            },
        );
        let without = decision_card_digest(&req.id, None, "Which one?", None, &two());
        let later = decision_card_digest(&req.id, Some(T0 + 300_001), "Which one?", None, &two());
        for digest in [without, later] {
            assert_eq!(
                r.answer_from_device(&DeviceDecide {
                    tag: TAG,
                    request_id: &req.id,
                    card_digest: &digest,
                    answer: &pick("approve"),
                    signed_at_ms: c.wall_ms(),
                    device_name: PHONE,
                }),
                DeviceDecideResult::RequestChanged
            );
        }
        let right = decision_card_digest(&req.id, Some(T0 + 300_000), "Which one?", None, &two());
        assert_eq!(
            r.answer_from_device(&DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &right,
                answer: &pick("approve"),
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            }),
            DeviceDecideResult::Applied
        );
    }

    /// A deadline taken from the clock has nanoseconds. What goes on the wire must
    /// be exactly `.mmmZ`, and the digest a phone derives from that string must be
    /// the one the host holds.
    #[test]
    fn a_nanosecond_deadline_reaches_the_wire_cut_to_the_millisecond() {
        let (mut r, c) = registry();
        let nanos = chrono::DateTime::from_timestamp((T0 + 300_000) / 1000, 841_941_001).unwrap();
        let req = raise_with(
            &mut r,
            TAG,
            "Which one?",
            None,
            two(),
            DecisionMeta {
                deadline: Some(nanos),
                ..DecisionMeta::default()
            },
        );
        let wire = serde_json::to_value(&req.msg).unwrap();
        let text = wire["deadline"].as_str().unwrap().to_string();
        let fraction = text.split('.').nth(1).expect("a fractional part");
        assert_eq!(fraction.len(), 4, "exactly .mmmZ on the wire: {text}");
        assert!(text.ends_with(".841Z"), "{text}");
        // The phone parses the string to milliseconds and hashes them.
        let ms = chrono::DateTime::parse_from_rfc3339(&text)
            .unwrap()
            .timestamp_millis();
        let phone = decision_card_digest(&req.id, Some(ms), "Which one?", None, &two());
        assert_eq!(
            r.answer_from_device(&DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &phone,
                answer: &pick("approve"),
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            }),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn a_decision_that_stays_on_the_host_is_not_answerable_and_stays_open() {
        let (mut r, c) = registry();
        let five = raise(&mut r, TAG, many(5));
        let hidden = raise_with(
            &mut r,
            "focus-b",
            "Is this \u{202E}safe?",
            None,
            two(),
            DecisionMeta::default(),
        );
        let long = raise_with(
            &mut r,
            "focus-c",
            &"x".repeat(4_001),
            None,
            two(),
            DecisionMeta::default(),
        );
        for (mut req, tag) in [(five, TAG), (hidden, "focus-b"), (long, "focus-c")] {
            assert_eq!(
                answer(&mut r, tag, &req, &pick("approve"), c.wall_ms(), PHONE),
                DeviceDecideResult::NotAnswerable,
                "{tag}: content is judged before the choice"
            );
            assert_eq!(
                answer(
                    &mut r,
                    tag,
                    &req,
                    &DeviceDecisionAnswer::Dismiss,
                    c.wall_ms(),
                    PHONE
                ),
                DeviceDecideResult::NotAnswerable,
                "{tag}: even a Dismiss"
            );
            assert!(still_open(&mut req), "{tag}");
            // The Mac still answers it.
            let first_choice = match &req.msg {
                ServerMsg::DecisionRequest { choices, .. } => choices[0].id.clone(),
                _ => unreachable!(),
            };
            assert!(matches!(
                r.answer(&req.id, Some(first_choice)),
                AnswerOutcome::Answered { .. }
            ));
        }
    }

    #[test]
    fn the_digest_is_judged_before_the_content_rule() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, many(5));
        assert_eq!(
            r.answer_from_device(&DeviceDecide {
                tag: TAG,
                request_id: &req.id,
                card_digest: &"A".repeat(43),
                answer: &pick("c0"),
                signed_at_ms: c.wall_ms(),
                device_name: PHONE,
            }),
            DeviceDecideResult::RequestChanged
        );
    }

    #[test]
    fn a_choice_that_was_not_offered_is_malformed_and_the_request_stays_open() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let mut req = raise(&mut r, TAG, two());
        for bad in [
            "",
            "Approve",
            "approve ",
            "APPROVE",
            "approve\n",
            "free text",
        ] {
            assert_eq!(
                device_answers(&mut r, &c, &req, &pick(bad), PHONE),
                DeviceDecideResult::Malformed,
                "{bad:?}"
            );
        }
        assert_eq!(
            device_answers(&mut r, &c, &req, &DeviceDecisionAnswer::Unknown, PHONE),
            DeviceDecideResult::Malformed
        );
        assert!(still_open(&mut req));
        assert!(drain(&mut rx).is_empty(), "nothing was announced");
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("reject"), PHONE),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn the_content_rule_is_judged_before_the_choice() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, many(5));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("not-offered"), PHONE),
            DeviceDecideResult::NotAnswerable
        );
    }

    #[test]
    fn a_signature_dated_more_than_ten_seconds_before_the_request_was_shown_is_clock_skew() {
        let (mut r, c) = registry();
        let mut req = raise(&mut r, TAG, two());
        let shown = c.wall_ms();
        // 1 ms over the allowance: refused, and the request stays open.
        assert_eq!(
            answer(&mut r, TAG, &req, &pick("approve"), shown - 10_001, PHONE),
            DeviceDecideResult::ClockSkew
        );
        assert!(still_open(&mut req));
        // Exactly 10 s before is taken.
        assert_eq!(
            answer(&mut r, TAG, &req, &pick("approve"), shown - 10_000, PHONE),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn the_skew_is_from_when_the_request_was_shown_not_when_it_was_asked_for() {
        // A request queued behind another is shown when it is promoted: a signature
        // from before that is a clock that is behind.
        let (mut r, c) = registry();
        let first = raise(&mut r, TAG, two());
        let (id, _rx, shown) = r.submit(TAG.into(), "Second?".into(), None, two(), None);
        assert!(shown.is_none());
        c.advance(Duration::from_secs(120));
        let promoted = match r.answer(&first.id, Some("approve".into())) {
            AnswerOutcome::Answered { promoted } => *promoted.expect("the next is promoted"),
            other => panic!("{other:?}"),
        };
        let second = Raised {
            id: id.clone(),
            msg: promoted,
            rx: oneshot::channel().1,
        };
        let promoted_at = c.wall_ms();
        assert_eq!(
            answer(
                &mut r,
                TAG,
                &second,
                &pick("approve"),
                promoted_at - 60_000,
                PHONE
            ),
            DeviceDecideResult::ClockSkew
        );
        assert_eq!(
            answer(
                &mut r,
                TAG,
                &second,
                &pick("approve"),
                promoted_at - 10_000,
                PHONE
            ),
            DeviceDecideResult::Applied
        );
    }

    #[test]
    fn a_choice_not_offered_is_judged_before_the_clock() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        assert_eq!(
            answer(
                &mut r,
                TAG,
                &req,
                &pick("not-offered"),
                c.wall_ms() - 60_000,
                PHONE
            ),
            DeviceDecideResult::Malformed
        );
    }

    // ── an answer that takes ─────────────────────────────────────────────────

    #[test]
    fn a_device_choice_resolves_the_asker_and_is_announced_with_the_device_name() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let mut req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("reject"), PHONE),
            DeviceDecideResult::Applied
        );
        assert!(matches!(
            req.rx.try_recv(),
            Ok(DecisionOutcome::Answered(id)) if id == "reject"
        ));
        let notices = drain(&mut rx);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(
            resolved(&notices[0]),
            (
                req.id.clone(),
                DecisionResolution::Answered,
                Some("reject".into()),
                Some(PHONE.into())
            )
        );
        assert_eq!(r.active_request_id(TAG), None);
    }

    #[test]
    fn a_device_dismiss_resolves_the_asker_as_dismissed_and_names_the_device() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let mut req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &DeviceDecisionAnswer::Dismiss, PHONE),
            DeviceDecideResult::Applied
        );
        assert!(matches!(req.rx.try_recv(), Ok(DecisionOutcome::Dismissed)));
        let notices = drain(&mut rx);
        assert_eq!(notices.len(), 1);
        assert_eq!(
            resolved(&notices[0]),
            (
                req.id.clone(),
                DecisionResolution::Dismissed,
                None,
                Some(PHONE.into())
            )
        );
    }

    #[test]
    fn a_device_answer_then_the_macs_gets_already_answered_and_changes_nothing() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let mut req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
        assert!(matches!(
            r.answer(&req.id, Some("reject".into())),
            AnswerOutcome::AlreadyAnswered
        ));
        assert!(matches!(
            req.rx.try_recv(),
            Ok(DecisionOutcome::Answered(id)) if id == "approve"
        ));
        // One notice, the device's: the Mac's late answer announced nothing.
        let notices = drain(&mut rx);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(resolved(&notices[0]).3, Some(PHONE.into()));
    }

    #[test]
    fn of_two_devices_exactly_one_is_applied_and_the_other_is_told_who_won() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let mut req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("reject"), IPAD),
            elsewhere(Some(PHONE), Some("approve"))
        );
        // The first stands: the asker has it, and there is one notice.
        assert!(matches!(
            req.rx.try_recv(),
            Ok(DecisionOutcome::Answered(id)) if id == "approve"
        ));
        assert_eq!(drain(&mut rx).len(), 1);

        // The same when the first one dismissed.
        let req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &DeviceDecisionAnswer::Dismiss, IPAD),
            DeviceDecideResult::Applied
        );
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            elsewhere(Some(IPAD), None)
        );
    }

    #[test]
    fn the_same_device_answering_twice_is_told_it_answered_first() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            elsewhere(Some(PHONE), Some("approve"))
        );
    }

    #[test]
    fn a_timeout_then_a_device_answer_is_timed_out_and_the_asker_keeps_its_timeout() {
        let (mut r, c) = registry();
        let mut req = raise(&mut r, TAG, two());
        r.timeout_request(&req.id);
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::TimedOut
        );
        assert!(matches!(req.rx.try_recv(), Ok(DecisionOutcome::TimedOut)));
    }

    #[test]
    fn a_device_answer_promotes_the_next_queued_request_and_broadcasts_it_after_the_notice() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let first = raise(&mut r, TAG, two());
        let (second_id, mut second_rx, shown) =
            r.submit(TAG.into(), "Second?".into(), None, two(), None);
        assert!(shown.is_none(), "queued behind the first");
        assert_eq!(
            device_answers(&mut r, &c, &first, &pick("approve"), PHONE),
            DeviceDecideResult::Applied
        );
        let frames = drain(&mut rx);
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert_eq!(resolved(&frames[0]).0, first.id);
        match &frames[1] {
            ServerMsg::DecisionRequest {
                request_id, prompt, ..
            } => {
                assert_eq!(request_id, &second_id);
                assert_eq!(prompt, "Second?");
            }
            other => panic!("the promoted request was not broadcast: {other:?}"),
        }
        assert_eq!(r.active_request_id(TAG), Some(second_id.clone()));
        // And a device can answer it, from the frame it was shown.
        let second = Raised {
            id: second_id,
            msg: frames[1].clone(),
            rx: oneshot::channel().1,
        };
        assert!(matches!(
            second_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            device_answers(&mut r, &c, &second, &pick("reject"), IPAD),
            DeviceDecideResult::Applied
        );
        assert!(matches!(
            second_rx.try_recv(),
            Ok(DecisionOutcome::Answered(id)) if id == "reject"
        ));
    }

    #[test]
    fn a_refused_answer_promotes_nothing_and_announces_nothing() {
        let (mut r, c) = registry();
        let (tx, mut rx) = broadcast::channel(16);
        r.configure_broadcast(tx);
        let first = raise(&mut r, TAG, two());
        let _queued = r.submit(TAG.into(), "Second?".into(), None, two(), None);
        assert_eq!(
            device_answers(&mut r, &c, &first, &pick("nope"), PHONE),
            DeviceDecideResult::Malformed
        );
        assert!(drain(&mut rx).is_empty());
        assert_eq!(r.active_request_id(TAG), Some(first.id.clone()));
        assert_eq!(r.queued_count(TAG), 1);
    }

    // ── the endings ring ─────────────────────────────────────────────────────

    #[test]
    fn an_ending_is_remembered_for_ten_minutes_and_then_forgotten() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        r.answer(&req.id, Some("approve".into()));
        c.advance(Duration::from_secs(9 * 60 + 59));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            elsewhere(None, Some("approve")),
            "still told at 9 min 59 s"
        );
        c.advance(Duration::from_secs(2));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending,
            "gone after 10 minutes"
        );
    }

    #[test]
    fn a_timeout_is_forgotten_after_ten_minutes_too() {
        let (mut r, c) = registry();
        let req = raise(&mut r, TAG, two());
        r.timeout_request(&req.id);
        c.advance(Duration::from_secs(9 * 60));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::TimedOut
        );
        c.advance(Duration::from_secs(61));
        assert_eq!(
            device_answers(&mut r, &c, &req, &pick("approve"), PHONE),
            DeviceDecideResult::NotPending
        );
    }

    #[test]
    fn the_ring_keeps_256_endings_and_evicts_the_oldest_first() {
        let (mut r, c) = registry();
        let mut ended = Vec::new();
        for _ in 0..ENDINGS_CAP {
            let req = raise(&mut r, TAG, two());
            r.answer(&req.id, Some("approve".into()));
            ended.push(req);
        }
        // 256 endings: every one is still told, the oldest included.
        assert_eq!(
            device_answers(&mut r, &c, &ended[0], &pick("approve"), PHONE),
            elsewhere(None, Some("approve")),
            "the oldest of 256 is kept"
        );
        // A 257th evicts the oldest only.
        let req = raise(&mut r, TAG, two());
        r.answer(&req.id, Some("reject".into()));
        ended.push(req);
        assert_eq!(
            device_answers(&mut r, &c, &ended[0], &pick("approve"), PHONE),
            DeviceDecideResult::NotPending,
            "the oldest is evicted by the 257th"
        );
        assert_eq!(
            device_answers(&mut r, &c, &ended[1], &pick("approve"), PHONE),
            elsewhere(None, Some("approve")),
            "the next oldest is kept"
        );
        assert_eq!(
            device_answers(&mut r, &c, ended.last().unwrap(), &pick("approve"), PHONE),
            elsewhere(None, Some("reject")),
            "the newest is kept"
        );
    }

    // ── what the registry stamps on what it shows ────────────────────────────

    fn gate_on() -> (Arc<AtomicBool>, DeviceGate) {
        let on = Arc::new(AtomicBool::new(true));
        let seen = Arc::clone(&on);
        // The switch is on, except for a focus the gate keeps closed.
        let gate: DeviceGate =
            Arc::new(move |tag: &str| tag != "sensitive-focus" && seen.load(Ordering::SeqCst));
        (on, gate)
    }

    #[test]
    fn with_no_gate_installed_nothing_is_open_to_devices() {
        let (mut r, _c) = registry();
        let req = raise(&mut r, TAG, two());
        assert_eq!(facts_of(&req.msg), (false, None, false));
        assert_eq!(
            r.facts_for(TAG),
            DecisionFacts {
                may_answer: false,
                stays_on_host: None
            }
        );
        assert!(r.restamp_active().iter().all(|m| !facts_of(m).0));
    }

    #[test]
    fn a_request_is_stamped_open_when_the_gate_allows_its_focus_and_its_content_fits() {
        let (mut r, _c) = registry();
        let (_on, gate) = gate_on();
        r.configure_device_gate(gate);
        let req = raise(&mut r, TAG, two());
        assert_eq!(facts_of(&req.msg), (true, None, false));
        assert_eq!(
            r.facts_for(TAG),
            DecisionFacts {
                may_answer: true,
                stays_on_host: None
            }
        );
        // Four choices fit; the gate's word is per focus.
        let four = raise(&mut r, "focus-b", many(4));
        assert_eq!(facts_of(&four.msg), (true, None, false));
        let closed = raise(&mut r, "sensitive-focus", two());
        assert_eq!(facts_of(&closed.msg), (false, None, false));
        assert!(!r.facts_for("sensitive-focus").may_answer);
    }

    #[test]
    fn a_request_whose_content_keeps_it_on_the_host_says_why_and_is_never_open() {
        let (mut r, _c) = registry();
        let (_on, gate) = gate_on();
        r.configure_device_gate(gate);
        let five = raise(&mut r, "focus-1", many(5));
        let hidden = raise_with(
            &mut r,
            "focus-2",
            "Is this \u{200B}fine?",
            None,
            two(),
            DecisionMeta::default(),
        );
        let long = raise_with(
            &mut r,
            "focus-3",
            "p",
            Some(&"x".repeat(4_001)),
            two(),
            DecisionMeta::default(),
        );
        for (req, tag, why) in [
            (five, "focus-1", DecisionStay::TooManyChoices),
            (hidden, "focus-2", DecisionStay::HiddenCharacters),
            (long, "focus-3", DecisionStay::TooLong),
        ] {
            assert_eq!(facts_of(&req.msg), (false, Some(why), false), "{why:?}");
            // The gate allows the focus; the content is what keeps it.
            let facts = r.facts_for(tag);
            assert_eq!(
                facts,
                DecisionFacts {
                    may_answer: true,
                    stays_on_host: Some(why)
                },
                "{why:?}"
            );
            assert!(
                !device_may_answer_decision(facts, true, true, DeviceKind::Iphone),
                "{why:?}"
            );
        }
    }

    #[test]
    fn the_facts_follow_the_open_request_and_end_with_it() {
        let (mut r, _c) = registry();
        let (_on, gate) = gate_on();
        r.configure_device_gate(gate);
        let req = raise(&mut r, TAG, many(5));
        assert_eq!(
            r.facts_for(TAG).stays_on_host,
            Some(DecisionStay::TooManyChoices)
        );
        r.answer(&req.id, Some("c0".into()));
        // Nothing open on the focus: only the gate speaks.
        assert_eq!(
            r.facts_for(TAG),
            DecisionFacts {
                may_answer: true,
                stays_on_host: None
            }
        );
    }

    #[test]
    fn a_change_of_the_switch_restamps_every_open_request_and_only_those() {
        let (mut r, _c) = registry();
        let (on, gate) = gate_on();
        r.configure_device_gate(gate);
        let a = raise(&mut r, "focus-a", two());
        let b = raise(&mut r, "focus-b", many(5));
        let (_queued_id, _rx, shown) =
            r.submit("focus-a".into(), "Later?".into(), None, two(), None);
        assert!(shown.is_none());
        assert!(facts_of(&a.msg).0);

        on.store(false, Ordering::SeqCst);
        let mut frames = r.restamp_active();
        frames.sort_by_key(|m| match m {
            ServerMsg::DecisionRequest { tag, .. } => tag.clone(),
            _ => String::new(),
        });
        assert_eq!(frames.len(), 2, "the two open requests, not the queued one");
        assert_eq!(facts_of(&frames[0]), (false, None, false), "focus-a");
        assert_eq!(
            facts_of(&frames[1]),
            (false, Some(DecisionStay::TooManyChoices), false),
            "focus-b"
        );

        on.store(true, Ordering::SeqCst);
        let mut frames = r.restamp_active();
        frames.sort_by_key(|m| match m {
            ServerMsg::DecisionRequest { tag, .. } => tag.clone(),
            _ => String::new(),
        });
        assert_eq!(facts_of(&frames[0]), (true, None, false), "focus-a");
        assert_eq!(
            facts_of(&frames[1]),
            (false, Some(DecisionStay::TooManyChoices), false),
            "focus-b: the content still keeps it"
        );
        // The frames are the same requests (same ids), nothing else changed.
        let ids: Vec<_> = frames
            .iter()
            .map(|m| match m {
                ServerMsg::DecisionRequest { request_id, .. } => request_id.clone(),
                _ => unreachable!(),
            })
            .collect();
        assert!(ids.contains(&a.id) && ids.contains(&b.id));
    }

    #[test]
    fn a_request_promoted_from_the_queue_is_stamped_by_the_gate_as_it_stands_then() {
        let (mut r, _c) = registry();
        let (on, gate) = gate_on();
        r.configure_device_gate(gate);
        on.store(false, Ordering::SeqCst);
        let first = raise(&mut r, TAG, two());
        assert!(!facts_of(&first.msg).0);
        let (_id, _rx, shown) = r.submit(TAG.into(), "Second?".into(), None, two(), None);
        assert!(shown.is_none());
        on.store(true, Ordering::SeqCst);
        let promoted = match r.answer(&first.id, Some("approve".into())) {
            AnswerOutcome::Answered { promoted } => *promoted.expect("promoted"),
            other => panic!("{other:?}"),
        };
        assert_eq!(facts_of(&promoted), (true, None, false));
    }

    #[test]
    fn what_a_re_broadcast_of_presence_carries_keeps_the_facts() {
        // A change of presence re-sends each open request: the facts stamped on it stay.
        let (mut r, _c) = registry();
        let (_on, gate) = gate_on();
        r.configure_device_gate(gate);
        let req = raise(&mut r, TAG, two());
        r.add_operator("app");
        let frames = r.set_presence("app", Presence::Away);
        assert_eq!(frames.len(), 1);
        assert_eq!(facts_of(&frames[0]), (true, None, false));
        assert_eq!(request_id_of(&frames[0]), req.id);
    }

    fn request_id_of(m: &ServerMsg) -> String {
        match m {
            ServerMsg::DecisionRequest { request_id, .. } => request_id.clone(),
            other => panic!("{other:?}"),
        }
    }
}
