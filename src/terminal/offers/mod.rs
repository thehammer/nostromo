//! Commands an agent offers, bound to the conversation that shows them.
//!
//! An agent offers a local command by calling `nostromo.offer_command`. The
//! operator app shows it as a card at that tool call, and one gesture on the Mac
//! runs it ([`crate::terminal::run`]). This module decides **which offers can
//! run**, and where.
//!
//! **The binding.** The MCP hello's `pty_id` is self-declared, so a session can
//! claim another focus's tag. What no session can forge is its own stdout: it is
//! a pipe only the daemon holds. An offer becomes *live* only when two things
//! pair up, whichever arrives first, within [`PAIRING_WINDOW`]:
//!
//! * the **pending** offer: an MCP call claiming tag `T` with arguments `A`
//!   ([`OfferRegistry::offer`]); and
//! * the **observation**: the stdout reader of focus `F` saw a live `tool_use`
//!   of the offer tool with input `I` ([`OfferRegistry::observe`]).
//!
//! They pair when `T == F` and `command`, `note` and `replaces` are
//! byte-identical, oldest first per focus. A spoofer in focus A claiming F gets
//! a pending offer under F that F's stdout never shows: nothing becomes
//! runnable in F. A's own observation finds no offer claimed by A and becomes
//! `not_runnable_here` (copy only); when an offer with identical arguments was
//! claimed by another tag in that window the mismatch is audited.
//! Scrollback and replayed lines never reach [`OfferRegistry::observe`]: they
//! come from files any local process can write.
//!
//! Everything is memory only: offers expire with their session
//! ([`OfferRegistry::session_ended`]), with the daemon, and after
//! [`OFFER_TTL_HOURS`] hours. The audit trail gets ids, counts and a SHA-256,
//! never the command.

pub mod text;

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;
use uuid::Uuid;

use super::audit::{AuditEvent, AuditLog};
use super::run::RunRefusal;
use super::staging::text::sanitize_agent_name;
use crate::ipc::peer::SensitiveTags;
use crate::ipc::protocol::{CommandOfferWire, OfferState, RunGesture, ServerMsg};

pub use text::{validate_offer, OfferTextCode};

/// The tool names the CLI gives `nostromo.offer_command` in an assistant line
/// (an MCP server's tool, prefixed by the harness; both spellings of the dot).
pub const OFFER_TOOL_NAMES: [&str; 2] = [
    "mcp__nostromo__nostromo_offer_command",
    "mcp__nostromo__nostromo.offer_command",
];

/// How far apart an offer call and its observed tool call may be.
pub const PAIRING_WINDOW_SECS: i64 = 30;
/// How long after a card could be seen that it may be run.
pub const RUNNABLE_DELAY_SECS: i64 = 1;
/// How long an offer lives.
pub const OFFER_TTL_HOURS: i64 = 12;
/// Offer calls one focus may make per rolling hour.
pub const CALLS_PER_HOUR: usize = 30;
/// Live offers one focus may hold.
pub const MAX_LIVE_PER_FOCUS: usize = 20;
/// Pending offers one claimed focus may hold (the oldest is dropped).
pub const MAX_PENDING_PER_TAG: usize = 10;
/// The most lines an offer may have to run on one gesture (⌘+click). A longer
/// one runs only through the review gesture, which shows the whole text.
pub const RUN_NOW_MAX_LINES: usize = 6;
/// The longest line, in characters, an offer may have to run on one gesture:
/// what a card can show in full without scrolling sideways. A longer line runs
/// only through the review gesture.
pub const RUN_NOW_MAX_LINE_CHARS: usize = 200;
/// Refused calls remembered per focus, to settle the tool calls that follow them.
const MAX_REFUSED_PER_TAG: usize = 10;
/// Offers that are no longer runnable, kept per focus so their cards still
/// show their state.
const KEEP_SETTLED_PER_TAG: usize = 50;
/// How long a claim is remembered, for the mismatch audit.
const CLAIM_MEMORY_SECS: i64 = 2 * PAIRING_WINDOW_SECS;
const HOUR_SECS: i64 = 3_600;
/// The `retry_after` of a refusal that has no natural end sooner, at most.
const MAX_RETRY_AFTER: u64 = HOUR_SECS as u64;

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Is any app that can show offers connected, and is any switch on?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferOperators {
    /// No verified app that declared `command_offers_ui` is connected.
    None,
    /// Some are, and every one has offers off.
    Off,
    On,
}

/// What an offer call carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferArgs {
    pub command: String,
    pub note: Option<String>,
    /// The id of an offer of the same focus this one replaces.
    pub replaces: Option<String>,
}

impl OfferArgs {
    /// The arguments as an assistant line's `tool_use.input` carries them, or
    /// `None` when it is not exactly what the tool takes (a key outside the
    /// closed set, a value that is not a string).
    pub fn from_input(input: &Value) -> Option<Self> {
        let obj = input.as_object()?;
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "command" | "note" | "replaces"))
        {
            return None;
        }
        let string = |key: &str| -> Result<Option<String>, ()> {
            match obj.get(key) {
                None => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(()),
            }
        };
        Some(Self {
            command: string("command").ok()??,
            note: string("note").ok()?,
            replaces: string("replaces").ok()?,
        })
    }
}

/// Who sent an offer call, as far as the daemon knows: the MCP connection (a
/// counter of this daemon's, never 0 for a real one) and the pid of the process
/// at its other end when the OS reports one. Self-declared tags prove nothing;
/// this is what an audit line can say about a call that claims a focus it may
/// not be in. Never the command text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfferCaller {
    pub conn: u64,
    pub pid: Option<i32>,
}

impl OfferCaller {
    /// A call whose connection is not known (an in-process call).
    pub fn unknown() -> Self {
        Self { conn: 0, pid: None }
    }

    fn conn_field(self) -> Option<u64> {
        (self.conn != 0).then_some(self.conn)
    }
}

/// A successful offer call: all the agent is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferAck {
    pub offer_id: String,
    pub expires_at: DateTime<Utc>,
}

/// Why an offer call was refused. Nothing was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferRefusal {
    pub code: &'static str,
    pub detail: Option<String>,
    pub retry_after: Option<u64>,
}

impl OfferRefusal {
    fn new(code: &'static str) -> Self {
        Self {
            code,
            detail: None,
            retry_after: None,
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn retry_after(mut self, seconds: i64) -> Self {
        self.retry_after = Some((seconds.max(1) as u64).min(MAX_RETRY_AFTER));
        self
    }
}

/// An offer a run may start from: what to run and where, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnableOffer {
    pub offer_id: String,
    pub command: String,
    pub cwd: String,
}

/// The directory a focus's run (and so its offer card) uses: where the focus's
/// session was started, which is `projectPath ?? (noCodebase ? workingDirectory
/// : nil)` in the Mac app, and `$HOME` when there is none. The one function the
/// card and the run share: the offer stores the result and the run reads it back.
pub fn focus_cwd(session_cwd: Option<&Path>) -> String {
    match session_cwd {
        Some(p) if p.is_absolute() => p.display().to_string(),
        _ => super::home_dir().display().to_string(),
    }
}

struct Session {
    generation: u64,
    cwd: String,
}

struct Pending {
    offer_id: String,
    tag: String,
    agent: String,
    args: OfferArgs,
    at: DateTime<Utc>,
    /// Arrival order across pending and refused claims (the pairing's tie-break).
    seq: u64,
    caller: OfferCaller,
}

/// A call that was refused (no operator, offers off, a limit) but whose own
/// tool call is still to be, or already was, seen on its focus's stdout: that
/// tool call is the refused one's, never a later successful call's.
struct Refused {
    tag: String,
    args: OfferArgs,
    at: DateTime<Utc>,
    seq: u64,
}

struct Observation {
    tag: String,
    generation: u64,
    tool_use_id: String,
    args: OfferArgs,
    cwd: String,
    at: DateTime<Utc>,
}

struct Offer {
    offer_id: String,
    tag: String,
    generation: u64,
    tool_use_id: String,
    args: OfferArgs,
    agent: String,
    cwd: String,
    offered_at: DateTime<Utc>,
    runnable_after: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    /// Never `Pending` and never `Disabled` (that one is the switch, read at
    /// the time).
    state: OfferState,
}

/// An offer call recently made, for the mismatch audit.
struct Claim {
    tag: String,
    args: OfferArgs,
    at: DateTime<Utc>,
    caller: OfferCaller,
}

struct Inner {
    operators: OfferOperators,
    sensitive: SensitiveTags,
    next_generation: u64,
    sessions: HashMap<String, Session>,
    pending: Vec<Pending>,
    refused: Vec<Refused>,
    next_seq: u64,
    observations: Vec<Observation>,
    offers: Vec<Offer>,
    /// When each focus's offer calls were counted, within the hour.
    calls: HashMap<String, VecDeque<DateTime<Utc>>>,
    claims: VecDeque<Claim>,
    conns: HashMap<String, UnboundedSender<ServerMsg>>,
    /// Tags whose list changed in this call: sent when it ends.
    dirty: BTreeSet<String>,
    events: Vec<AuditEvent>,
}

impl Inner {
    fn audit_tag(&self, tag: &str) -> String {
        if self.sensitive.tag_is_sensitive(tag) {
            self.sensitive.opaque_tag(tag)
        } else {
            tag.to_owned()
        }
    }

    fn unbound(&mut self, tag: &str, caller: OfferCaller) {
        let tag = self.audit_tag(tag);
        self.event(AuditEvent::OfferUnbound {
            tag,
            caller_conn: caller.conn_field(),
            caller_pid: caller.pid,
        });
    }

    fn state_of(&self, offer: &Offer) -> OfferState {
        if offer.state == OfferState::Live && self.operators == OfferOperators::Off {
            OfferState::Disabled
        } else {
            offer.state
        }
    }

    fn wire(&self, offer: &Offer) -> CommandOfferWire {
        CommandOfferWire {
            offer_id: offer.offer_id.clone(),
            tool_use_id: offer.tool_use_id.clone(),
            command: offer.args.command.clone(),
            // An empty note is no note.
            note: offer.args.note.clone().filter(|n| !n.is_empty()),
            agent: offer.agent.clone(),
            cwd: offer.cwd.clone(),
            offered_at: offer.offered_at,
            runnable_after: offer.runnable_after,
            expires_at: offer.expires_at,
            state: self.state_of(offer),
        }
    }

    fn list(&self, tag: &str) -> Vec<CommandOfferWire> {
        self.offers
            .iter()
            .filter(|o| o.tag == tag)
            .map(|o| self.wire(o))
            .collect()
    }

    fn send_list(&self, tag: &str) {
        let msg = ServerMsg::CommandOffers {
            tag: tag.to_string(),
            offers: self.list(tag),
        };
        for tx in self.conns.values().filter(|tx| !tx.is_closed()) {
            let _ = tx.send(msg.clone());
        }
    }

    fn live_count(&self, tag: &str) -> usize {
        self.offers
            .iter()
            .filter(|o| o.tag == tag && o.state == OfferState::Live)
            .count()
    }

    fn event(&mut self, event: AuditEvent) {
        self.events.push(event);
    }

    fn expire_offer(&mut self, index: usize, state: OfferState, reason: &str) {
        let offer = &mut self.offers[index];
        offer.state = state;
        let (offer_id, tag) = (offer.offer_id.clone(), offer.tag.clone());
        self.dirty.insert(tag);
        self.event(AuditEvent::OfferExpired {
            offer_id,
            reason: reason.to_string(),
        });
    }

    /// Everything that has run out by `now`.
    fn sweep(&mut self, now: DateTime<Utc>) {
        let window = chrono::Duration::seconds(PAIRING_WINDOW_SECS);
        // Offers that were never matched by an observation.
        let mut dropped: Vec<(String, OfferCaller)> = Vec::new();
        self.pending.retain(|p| {
            let keep = now - p.at < window;
            if !keep {
                dropped.push((p.tag.clone(), p.caller));
            }
            keep
        });
        for (tag, caller) in dropped {
            self.unbound(&tag, caller);
        }
        self.refused.retain(|r| now - r.at < window);
        // Tool calls that no offer claimed by their own focus matched.
        let stale: Vec<Observation> = {
            let (stale, fresh): (Vec<_>, Vec<_>) = std::mem::take(&mut self.observations)
                .into_iter()
                .partition(|o| now - o.at >= window);
            self.observations = fresh;
            stale
        };
        for obs in stale {
            self.settle_observation(obs);
        }
        for index in 0..self.offers.len() {
            let o = &self.offers[index];
            if o.state == OfferState::Live && now >= o.expires_at {
                self.expire_offer(index, OfferState::Expired, "ttl");
            }
        }
        self.claims
            .retain(|c| now - c.at < chrono::Duration::seconds(CLAIM_MEMORY_SECS));
        self.calls.retain(|_, times| {
            while times
                .front()
                .is_some_and(|t| now - *t >= chrono::Duration::seconds(HOUR_SECS))
            {
                times.pop_front();
            }
            !times.is_empty()
        });
    }

    /// An observation nobody claimed: its card is shown with copy only, and an
    /// identical offer claimed by another focus is a mismatch worth a line.
    fn settle_observation(&mut self, obs: Observation) {
        let window = chrono::Duration::seconds(PAIRING_WINDOW_SECS);
        let claimed_by = self
            .claims
            .iter()
            .find(|c| c.tag != obs.tag && c.args == obs.args && (c.at - obs.at).abs() <= window)
            .map(|c| (c.tag.clone(), c.caller));
        if let Some((claimed, caller)) = claimed_by {
            let (observed_tag, claimed_tag) = (self.audit_tag(&obs.tag), self.audit_tag(&claimed));
            self.event(AuditEvent::OfferMismatch {
                observed_tag,
                claimed_tag,
                caller_conn: caller.conn_field(),
                caller_pid: caller.pid,
            });
        }
        let offer = Offer {
            offer_id: Uuid::new_v4().to_string(),
            agent: sanitize_agent_name(None, &obs.tag),
            tag: obs.tag.clone(),
            generation: obs.generation,
            tool_use_id: obs.tool_use_id,
            args: obs.args,
            cwd: obs.cwd,
            offered_at: obs.at,
            runnable_after: obs.at,
            expires_at: obs.at + chrono::Duration::hours(OFFER_TTL_HOURS),
            state: OfferState::NotRunnableHere,
        };
        self.dirty.insert(obs.tag);
        self.offers.push(offer);
    }

    /// A pending offer and an observation of the same focus met: it is live.
    fn go_live(&mut self, pending: Pending, obs: Observation, now: DateTime<Utc>) {
        let replaced = pending.args.replaces.clone();
        let offer = Offer {
            offer_id: pending.offer_id.clone(),
            tag: pending.tag.clone(),
            generation: obs.generation,
            tool_use_id: obs.tool_use_id.clone(),
            args: pending.args,
            agent: pending.agent,
            cwd: obs.cwd,
            offered_at: pending.at,
            runnable_after: now + chrono::Duration::seconds(RUNNABLE_DELAY_SECS),
            expires_at: pending.at + chrono::Duration::hours(OFFER_TTL_HOURS),
            state: OfferState::Live,
        };
        let tag = offer.tag.clone();
        // The call-time limit does not see offers still waiting to pair: make
        // room by ending the oldest live one, so a focus never holds more.
        while self.live_count(&tag) >= MAX_LIVE_PER_FOCUS {
            let oldest = self
                .offers
                .iter()
                .position(|o| o.tag == tag && o.state == OfferState::Live);
            match oldest {
                Some(index) => self.expire_offer(index, OfferState::Expired, "capacity"),
                None => break,
            }
        }
        self.dirty.insert(tag.clone());
        self.offers.push(offer);
        let audit = self.audit_tag(&tag);
        self.event(AuditEvent::OfferBound {
            offer_id: pending.offer_id,
            tag: audit,
            tool_use_id: obs.tool_use_id,
        });
        if let Some(old) = replaced {
            if let Some(index) = self
                .offers
                .iter()
                .position(|o| o.offer_id == old && o.tag == tag && o.state == OfferState::Live)
            {
                self.expire_offer(index, OfferState::Replaced, "replaced");
            }
            // A replaced offer still waiting to be matched is dropped.
            self.pending
                .retain(|p| !(p.offer_id == old && p.tag == tag));
        }
    }

    /// Keep the cards of the most recent settled offers of `tag` only.
    fn trim_settled(&mut self, tag: &str) {
        let settled: Vec<usize> = self
            .offers
            .iter()
            .enumerate()
            .filter(|(_, o)| o.tag == tag && o.state != OfferState::Live)
            .map(|(i, _)| i)
            .collect();
        let excess = settled.len().saturating_sub(KEEP_SETTLED_PER_TAG);
        if excess == 0 {
            return;
        }
        let drop: BTreeSet<usize> = settled.into_iter().take(excess).collect();
        let mut index = 0;
        self.offers.retain(|_| {
            let keep = !drop.contains(&index);
            index += 1;
            keep
        });
    }
}

/// The offers of this daemon. Share it by `Arc`: clones see the same offers.
pub struct OfferRegistry {
    inner: Mutex<Inner>,
    audit: AuditLog,
    clock: Mutex<Clock>,
}

impl OfferRegistry {
    pub fn new(audit: AuditLog) -> Arc<Self> {
        let clock: Clock = Arc::new(Utc::now);
        Arc::new(Self {
            inner: Mutex::new(Inner {
                operators: OfferOperators::None,
                sensitive: SensitiveTags::in_memory(),
                next_generation: 1,
                sessions: HashMap::new(),
                pending: Vec::new(),
                refused: Vec::new(),
                next_seq: 0,
                observations: Vec::new(),
                offers: Vec::new(),
                calls: HashMap::new(),
                claims: VecDeque::new(),
                conns: HashMap::new(),
                dirty: BTreeSet::new(),
                events: Vec::new(),
            }),
            audit,
            clock: Mutex::new(clock),
        })
    }

    /// Which focus tags are sensitive: they are named in the audit by their
    /// opaque form.
    pub fn set_sensitive_tags(&self, sensitive: SensitiveTags) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sensitive = sensitive;
    }

    /// The registry's clock (tests move their own).
    pub fn set_clock(&self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        *self.clock.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(clock);
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock.lock().unwrap_or_else(|e| e.into_inner()))()
    }

    /// Sweep expired offers about every second for as long as the registry
    /// lives. Every method also sweeps first, so this only keeps the app's
    /// cards current while nothing else happens.
    pub fn start_sweeper(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("offer-sweeper".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                match weak.upgrade() {
                    Some(registry) => registry.expire(registry.now()),
                    None => return,
                }
            });
        if let Err(e) = spawned {
            warn!("offer sweeper could not start: {e}");
        }
    }

    // ── sessions ─────────────────────────────────────────────────────────────

    /// A session for focus `tag` was started, in `cwd` (`None`: no folder, so
    /// `$HOME`). Returns its generation: only observations of the current
    /// generation count, and every offer of an earlier one ends.
    pub fn begin_session(&self, tag: &str, cwd: Option<&Path>) -> u64 {
        let now = self.now();
        self.with(|inner| {
            inner.sweep(now);
            let generation = inner.next_generation;
            inner.next_generation += 1;
            inner.sessions.insert(
                tag.to_string(),
                Session {
                    generation,
                    cwd: focus_cwd(cwd),
                },
            );
            inner.end_session_offers(tag, generation);
            generation
        })
    }

    /// The session of `generation` ended (its stdout closed): its live offers
    /// are `expired_session`, and tool calls waiting for an offer are settled.
    pub fn session_ended(&self, tag: &str, generation: u64) {
        let now = self.now();
        self.with(|inner| {
            inner.sweep(now);
            if inner
                .sessions
                .get(tag)
                .is_some_and(|s| s.generation == generation)
            {
                inner.sessions.remove(tag);
            }
            inner.end_session_offers(tag, generation + 1);
        });
    }

    // ── the two sides of the binding ─────────────────────────────────────────

    /// The MCP side: focus `claimed_tag` (self-declared) offers `args`. The
    /// checks run in a fixed order, the first failure refuses and creates
    /// nothing: no operator, offers off, the rate limits, the text, `replaces`.
    pub fn offer(
        &self,
        claimed_tag: &str,
        agent_name: Option<&str>,
        args: OfferArgs,
        now: DateTime<Utc>,
    ) -> Result<OfferAck, OfferRefusal> {
        self.offer_from(OfferCaller::unknown(), claimed_tag, agent_name, args, now)
    }

    /// [`Self::offer`], from a caller the audit can name. A refused call settles
    /// the tool call that made it (see [`Refused`]) so a retry binds its own.
    pub fn offer_from(
        &self,
        caller: OfferCaller,
        claimed_tag: &str,
        agent_name: Option<&str>,
        args: OfferArgs,
        now: DateTime<Utc>,
    ) -> Result<OfferAck, OfferRefusal> {
        self.with(|inner| {
            inner.sweep(now);
            let result = inner.offer(caller, claimed_tag, agent_name, args.clone(), now);
            if let Err(refusal) = &result {
                let tag = inner.audit_tag(claimed_tag);
                inner.event(AuditEvent::OfferRefused {
                    tag,
                    code: refusal.code.to_string(),
                    caller_conn: caller.conn_field(),
                    caller_pid: caller.pid,
                });
                inner.refuse_claim(claimed_tag, args, now);
            }
            result
        })
    }

    /// The stdout side: the reader of focus `tag`'s session of `generation` saw
    /// a live call of the offer tool, `tool_use_id`, with `input`. Never called
    /// for a replayed line or for scrollback.
    pub fn observe(
        &self,
        tag: &str,
        generation: u64,
        tool_use_id: &str,
        input: &Value,
        now: DateTime<Utc>,
    ) {
        self.with(|inner| {
            inner.sweep(now);
            inner.observe(tag, generation, tool_use_id, input, now);
        });
    }

    /// Everything that has run out by `now` ends: unmatched calls and
    /// observations after the pairing window, offers after twelve hours.
    pub fn expire(&self, now: DateTime<Utc>) {
        self.with(|inner| inner.sweep(now));
    }

    // ── the operator ─────────────────────────────────────────────────────────

    /// Whether an app that can show offers is connected and has them on. When it
    /// changes every focus's list is sent again (live offers read `disabled`
    /// while every switch is off).
    pub fn set_operators(&self, operators: OfferOperators) {
        let now = self.now();
        self.with(|inner| {
            inner.sweep(now);
            if inner.operators != operators {
                inner.operators = operators;
                let tags: Vec<String> = inner.offers.iter().map(|o| o.tag.clone()).collect();
                inner.dirty.extend(tags);
            }
        });
    }

    /// An operator connection that declared `command_offers_ui` is here: it is
    /// sent every focus's offers once and every change from now on.
    pub fn attach_conn(&self, conn_key: &str, tx: UnboundedSender<ServerMsg>) {
        let now = self.now();
        self.with(|inner| {
            inner.sweep(now);
            if inner.conns.contains_key(conn_key) {
                return;
            }
            let tags: BTreeSet<&str> = inner.offers.iter().map(|o| o.tag.as_str()).collect();
            for tag in tags {
                let _ = tx.send(ServerMsg::CommandOffers {
                    tag: tag.to_string(),
                    offers: inner.list(tag),
                });
            }
            inner.conns.insert(conn_key.to_string(), tx);
        });
    }

    pub fn detach_conn(&self, conn_key: &str) {
        self.with(|inner| {
            inner.conns.remove(conn_key);
        });
    }

    /// The offers of focus `tag` as the app is shown them (never a pending one).
    pub fn offers_for(&self, tag: &str) -> Vec<CommandOfferWire> {
        let now = self.now();
        self.with(|inner| {
            inner.sweep(now);
            inner.list(tag)
        })
    }

    // ── running an offer ─────────────────────────────────────────────────────

    /// May the offer `offer_id` of focus `tag` run now, as the app showed it
    /// (`sha256`, the lowercase hex digest of the text on the card) on this
    /// `gesture`? The checks run in order: the offer is live (an offer of
    /// another focus is as unknown), the gesture may run it (never `modal`;
    /// ⌘+click only an offer of at most [`RUN_NOW_MAX_LINES`] lines of at most
    /// [`RUN_NOW_MAX_LINE_CHARS`] characters), a second has passed since its card could be seen, the stored
    /// text is the text shown. What runs is the stored text, never the request's.
    pub fn check_run(
        &self,
        tag: &str,
        offer_id: &str,
        sha256: &str,
        gesture: RunGesture,
        now: DateTime<Utc>,
    ) -> Result<RunnableOffer, RunRefusal> {
        self.with(|inner| {
            inner.sweep(now);
            let Some(offer) = inner
                .offers
                .iter()
                .find(|o| o.offer_id == offer_id && o.tag == tag)
            else {
                return Err(RunRefusal::OfferNotLive("unknown"));
            };
            let state = inner.state_of(offer);
            if state != OfferState::Live {
                return Err(RunRefusal::OfferNotLive(state.name()));
            }
            // What one gesture may run (PRD D6): the review gesture shows the
            // whole text, so it runs anything; ⌘+click runs only what a card
            // shows in full; an offer is never run from the Run Command sheet.
            match gesture {
                RunGesture::Modal => return Err(RunRefusal::OfferWrongGesture),
                RunGesture::CmdRun if needs_review(&offer.args.command) => {
                    return Err(RunRefusal::OfferNeedsReview)
                }
                RunGesture::CmdRun | RunGesture::ShiftReview => {}
            }
            if now < offer.runnable_after {
                return Err(RunRefusal::OfferTooNew);
            }
            if sha256_hex(offer.args.command.as_bytes()) != sha256.to_ascii_lowercase() {
                return Err(RunRefusal::OfferChanged);
            }
            Ok(RunnableOffer {
                offer_id: offer.offer_id.clone(),
                command: offer.args.command.clone(),
                cwd: offer.cwd.clone(),
            })
        })
    }

    /// Is `offer_id` an offer of focus `tag` (in any state)? For the audit of an
    /// edited run, which names only an offer that exists.
    pub fn knows(&self, tag: &str, offer_id: &str) -> bool {
        self.with(|inner| {
            inner
                .offers
                .iter()
                .any(|o| o.offer_id == offer_id && o.tag == tag)
        })
    }

    // ── plumbing ─────────────────────────────────────────────────────────────

    /// Run `f` under the lock; when it ends send the lists it changed, then (the
    /// lock released) write the audit lines it gathered.
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let (result, events) = {
            let mut inner = self.lock();
            let result = f(&mut inner);
            let changed = std::mem::take(&mut inner.dirty);
            for tag in &changed {
                inner.trim_settled(tag);
            }
            for tag in &changed {
                inner.send_list(tag);
            }
            (result, std::mem::take(&mut inner.events))
        };
        for event in events {
            if let Err(e) = self.audit.append(&event) {
                warn!("offer audit append failed: {e}");
            }
        }
        result
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inner {
    fn offer(
        &mut self,
        caller: OfferCaller,
        claimed_tag: &str,
        agent_name: Option<&str>,
        args: OfferArgs,
        now: DateTime<Utc>,
    ) -> Result<OfferAck, OfferRefusal> {
        match self.operators {
            OfferOperators::None => {
                return Err(OfferRefusal::new("no_operator")
                    .detail("the Nostromo app is not open to show the offer"))
            }
            OfferOperators::Off => {
                return Err(
                    OfferRefusal::new("offers_disabled").detail("the user turned offers off")
                )
            }
            OfferOperators::On => {}
        }
        // The rate limits: a refused call is not counted, every other is.
        let hour = chrono::Duration::seconds(HOUR_SECS);
        if let Some(times) = self.calls.get(claimed_tag) {
            if times.len() >= CALLS_PER_HOUR {
                let oldest = times.front().copied().unwrap_or(now);
                return Err(OfferRefusal::new("rate_limited")
                    .detail("too many offers this hour")
                    .retry_after((oldest + hour - now).num_seconds()));
            }
        }
        if self.live_count(claimed_tag) >= MAX_LIVE_PER_FOCUS {
            let soonest = self
                .offers
                .iter()
                .filter(|o| o.tag == claimed_tag && o.state == OfferState::Live)
                .map(|o| o.expires_at)
                .min()
                .unwrap_or(now);
            return Err(OfferRefusal::new("rate_limited")
                .detail("20 offers are already live in this focus")
                .retry_after((soonest - now).num_seconds()));
        }
        self.calls
            .entry(claimed_tag.to_string())
            .or_default()
            .push_back(now);
        validate_offer(&args.command, args.note.as_deref())
            .map_err(|code| OfferRefusal::new(code.code()).detail(code.detail()))?;
        if let Some(replaces) = &args.replaces {
            let names_one = self.offers.iter().any(|o| {
                o.offer_id == *replaces && o.tag == claimed_tag && o.state == OfferState::Live
            }) || self
                .pending
                .iter()
                .any(|p| p.offer_id == *replaces && p.tag == claimed_tag);
            if !names_one {
                return Err(OfferRefusal::new("invalid_args")
                    .detail("replaces must name a live or pending offer of yours"));
            }
        }

        let offer_id = Uuid::new_v4().to_string();
        let agent = sanitize_agent_name(agent_name, claimed_tag);
        let tag_for_audit = self.audit_tag(claimed_tag);
        self.event(AuditEvent::OfferMade {
            offer_id: offer_id.clone(),
            tag: tag_for_audit,
            agent: agent.clone(),
            sha256: sha256_hex(args.command.as_bytes()),
            bytes: args.command.len(),
            lines: args.command.lines().count(),
            caller_conn: caller.conn_field(),
            caller_pid: caller.pid,
        });
        self.claims.push_back(Claim {
            tag: claimed_tag.to_string(),
            args: args.clone(),
            at: now,
            caller,
        });
        // At most ten wait: the oldest goes.
        let waiting: Vec<usize> = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, p)| p.tag == claimed_tag)
            .map(|(i, _)| i)
            .collect();
        if waiting.len() >= MAX_PENDING_PER_TAG {
            let dropped = self.pending.remove(waiting[0]);
            self.unbound(claimed_tag, dropped.caller);
        }
        let pending = Pending {
            offer_id: offer_id.clone(),
            tag: claimed_tag.to_string(),
            agent,
            args,
            at: now,
            seq: self.take_seq(),
            caller,
        };
        // The tool call may have been seen already: the oldest that matches
        // (calls are seen in the order they were made; the oldest unmatched one
        // is the one this call, the earliest still waiting, belongs to).
        let window = chrono::Duration::seconds(PAIRING_WINDOW_SECS);
        let seen = self.observations.iter().position(|o| {
            o.tag == pending.tag && o.args == pending.args && (now - o.at).abs() <= window
        });
        match seen {
            Some(index) => {
                let obs = self.observations.remove(index);
                self.go_live(pending, obs, now);
            }
            None => self.pending.push(pending),
        }
        Ok(OfferAck {
            offer_id,
            expires_at: now + chrono::Duration::hours(OFFER_TTL_HOURS),
        })
    }

    fn observe(
        &mut self,
        tag: &str,
        generation: u64,
        tool_use_id: &str,
        input: &Value,
        now: DateTime<Utc>,
    ) {
        let Some(session) = self
            .sessions
            .get(tag)
            .filter(|s| s.generation == generation)
        else {
            return;
        };
        let cwd = session.cwd.clone();
        let Some(args) = OfferArgs::from_input(input) else {
            return;
        };
        // The text a card shows is held to the same rules as an offer call: a
        // call that would have been refused has no card.
        if validate_offer(&args.command, args.note.as_deref()).is_err() {
            return;
        }
        let seen_before =
            self.offers.iter().any(|o| {
                o.tag == tag && o.generation == generation && o.tool_use_id == tool_use_id
            }) || self.observations.iter().any(|o| {
                o.tag == tag && o.generation == generation && o.tool_use_id == tool_use_id
            });
        if seen_before {
            return;
        }
        let obs = Observation {
            tag: tag.to_string(),
            generation,
            tool_use_id: tool_use_id.to_string(),
            args,
            cwd,
            at: now,
        };
        // Which call is this tool call? The NEWEST matching claim, pending or
        // refused. Claims of one focus with identical text are interchangeable
        // to the daemon, and a claim from a session that is not the focus
        // (a spoofer that guessed the text) can only have come earlier than the
        // focus's own call, which this tool call is: so the newest is the
        // focus's. Once the caller's identity is verified (plan
        // `mcp-caller-identity.md`) the claim whose verified caller is the
        // focus wins here instead, and this order is only the tie-break.
        let window = chrono::Duration::seconds(PAIRING_WINDOW_SECS);
        let pending = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, p)| p.tag == obs.tag && p.args == obs.args && (now - p.at).abs() <= window)
            .max_by_key(|(_, p)| p.seq)
            .map(|(index, p)| (index, p.seq));
        let refused = self
            .refused
            .iter()
            .enumerate()
            .filter(|(_, r)| r.tag == obs.tag && r.args == obs.args && (now - r.at).abs() <= window)
            .max_by_key(|(_, r)| r.seq)
            .map(|(index, r)| (index, r.seq));
        let pending_wins = match (pending, refused) {
            (Some((_, pending_seq)), Some((_, refused_seq))) => Some(pending_seq > refused_seq),
            (Some(_), None) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        };
        match (pending_wins, pending, refused) {
            (Some(true), Some((index, _)), _) => {
                let pending = self.pending.remove(index);
                self.go_live(pending, obs, now);
            }
            (Some(false), _, Some((index, _))) => {
                // The call was refused: its card shows, with copy only.
                self.refused.remove(index);
                self.settle_observation(obs);
            }
            _ => self.observations.push(obs),
        }
    }

    fn take_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    /// A call from `tag` was refused. Its own tool call, if already seen, is
    /// settled now (oldest matching one: calls are seen in order); if not yet
    /// seen it is remembered, so that call is settled when it arrives and a
    /// later successful call never takes it.
    fn refuse_claim(&mut self, tag: &str, args: OfferArgs, now: DateTime<Utc>) {
        let window = chrono::Duration::seconds(PAIRING_WINDOW_SECS);
        let seen = self
            .observations
            .iter()
            .position(|o| o.tag == tag && o.args == args && (now - o.at).abs() <= window);
        if let Some(index) = seen {
            let obs = self.observations.remove(index);
            self.settle_observation(obs);
            return;
        }
        let seq = self.take_seq();
        self.refused.push(Refused {
            tag: tag.to_string(),
            args,
            at: now,
            seq,
        });
        let held: Vec<usize> = self
            .refused
            .iter()
            .enumerate()
            .filter(|(_, r)| r.tag == tag)
            .map(|(i, _)| i)
            .collect();
        if held.len() > MAX_REFUSED_PER_TAG {
            self.refused.remove(held[0]);
        }
    }

    /// Offers of `tag` from a generation before `before` end with their session;
    /// so do the tool calls still waiting for an offer.
    fn end_session_offers(&mut self, tag: &str, before: u64) {
        for index in 0..self.offers.len() {
            let o = &self.offers[index];
            if o.tag == tag && o.generation < before && o.state == OfferState::Live {
                self.expire_offer(index, OfferState::ExpiredSession, "session");
            }
        }
        let gone: Vec<Observation> = {
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.observations)
                .into_iter()
                .partition(|o| o.tag == tag && o.generation < before);
            self.observations = kept;
            gone
        };
        for obs in gone {
            self.settle_observation(obs);
        }
    }
}

/// The calls of the offer tool an assistant line makes: `(tool_use id, input)`.
/// Nothing for any other line, nor for one tagged `isReplay` (the harness
/// echoing a line the host wrote): only the model's own live output counts.
pub fn offer_tool_uses(line: &str) -> Vec<(String, Value)> {
    // Most lines name no offer: skip the parse.
    if !line.contains("offer_command") {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    if v["type"] != "assistant" || v["isReplay"] == true {
        return Vec::new();
    }
    let Some(content) = v["message"]["content"].as_array() else {
        return Vec::new();
    };
    content
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .filter(|b| {
            b["name"]
                .as_str()
                .is_some_and(|n| OFFER_TOOL_NAMES.contains(&n))
        })
        .filter_map(|b| Some((b["id"].as_str()?.to_string(), b["input"].clone())))
        .collect()
}

/// Is `command` more than a card shows in full: it must be read in review.
fn needs_review(command: &str) -> bool {
    command.lines().count() > RUN_NOW_MAX_LINES
        || command
            .lines()
            .any(|line| line.chars().count() > RUN_NOW_MAX_LINE_CHARS)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
