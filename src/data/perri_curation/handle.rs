//! How a manual state is changed: [`QueueOp`] in, [`Applied`] or a closed
//! [`QueueOpError`] out.
//!
//! The queue source owns the ledger and the store, so a [`HiddenStoreHandle`]
//! sends each op to its run loop, which applies it, re-renders the queue (no
//! GitHub read) and answers.  Nothing here writes to GitHub.
//!
//! The handle has three modes ([`StoreMode`], chosen at daemon start from the
//! uplink configuration; see `docs/perri-queue.md`, "Several Macs"):
//!
//! - `Home`: this daemon keeps the states (the primary, or a daemon with no
//!   uplink).  Writes are applied here, and every change is offered to the
//!   uplink code through [`HiddenStoreHandle::subscribe_sync`].
//! - `Replica`: a personal satellite.  [`HiddenStoreHandle::snapshot`] is the
//!   last set the primary sent; a write or a history read goes up the uplink
//!   and waits at most [`REPLICA_TIMEOUT`].  No uplink, or no answer in time,
//!   is `primary_unreachable` and **nothing is applied here**.
//! - `Off`: a work satellite.  No manual states: every op is
//!   `not_on_this_mac`, the snapshot is empty.
//!
//! [`ManualStates`] is what the source keeps: the store, the audit log and the
//! clock.  [`decide`] is the transition itself, given what the ledger says
//! about the row.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

use super::audit::{AuditCause, AuditEntry, AuditEvent, AuditLog};
use super::clock::{QueueClock, SystemClock};
use super::store::{HiddenEntry, HiddenStore};
use super::{validate, ManualState, QueueGroup, SetBy, StoreMode};
use crate::ipc::protocol::PerriQueueVerb;

/// How long a replica waits for the primary to answer a write or a read.
pub const REPLICA_TIMEOUT: Duration = Duration::from_secs(5);

/// One change to a PR's manual state, as the caller gave it.  The arguments
/// are checked by [`validate`] when it is applied, so every write path gets
/// the same bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueOp {
    /// Someone else has it, or later.  `until` defaults to 7 days ahead;
    /// `resurface_on_new_head` defaults to true.
    Defer {
        repo: String,
        number: u64,
        reason: String,
        deferred_to: Option<String>,
        until: Option<String>,
        resurface_on_new_head: Option<bool>,
    },
    /// Not the operator's to review.  `until_head_changes` defaults to true.
    Ignore {
        repo: String,
        number: u64,
        reason: String,
        until: Option<String>,
        until_head_changes: Option<bool>,
    },
    /// Parked on purpose; survives rebases.
    Hold {
        repo: String,
        number: u64,
        reason: String,
        until: Option<String>,
    },
    /// Clear the manual state, or show a row waiting on its author in Needs
    /// you for this head.
    Unhide { repo: String, number: u64 },
}

impl QueueOp {
    /// The PR the op is about.
    pub fn pr(&self) -> (&str, u64) {
        match self {
            QueueOp::Defer { repo, number, .. }
            | QueueOp::Ignore { repo, number, .. }
            | QueueOp::Hold { repo, number, .. }
            | QueueOp::Unhide { repo, number } => (repo, *number),
        }
    }

    /// The op as the uplink carries it: the verb and the arguments it takes.
    pub fn to_wire(&self) -> WireOp {
        let (repo, number) = self.pr();
        let mut w = WireOp {
            op: PerriQueueVerb::Unhide,
            repo: repo.to_owned(),
            number,
            reason: None,
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
        };
        match self {
            QueueOp::Defer {
                reason,
                deferred_to,
                until,
                resurface_on_new_head,
                ..
            } => {
                w.op = PerriQueueVerb::Defer;
                w.reason = Some(reason.clone());
                w.deferred_to = deferred_to.clone();
                w.until = until.clone();
                w.resurface_on_new_head = *resurface_on_new_head;
            }
            QueueOp::Ignore {
                reason,
                until,
                until_head_changes,
                ..
            } => {
                w.op = PerriQueueVerb::Ignore;
                w.reason = Some(reason.clone());
                w.until = until.clone();
                w.until_head_changes = *until_head_changes;
            }
            QueueOp::Hold { reason, until, .. } => {
                w.op = PerriQueueVerb::Hold;
                w.reason = Some(reason.clone());
                w.until = until.clone();
            }
            QueueOp::Unhide { .. } => {}
        }
        w
    }

    /// The verb, as a closed word for logs.
    pub fn verb(&self) -> &'static str {
        match self {
            QueueOp::Defer { .. } => "defer",
            QueueOp::Ignore { .. } => "ignore",
            QueueOp::Hold { .. } => "hold",
            QueueOp::Unhide { .. } => "unhide",
        }
    }
}

/// A [`QueueOp`] spread into the fields `ClientMsg::PerriHiddenWrite` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireOp {
    pub op: PerriQueueVerb,
    pub repo: String,
    pub number: u64,
    pub reason: Option<String>,
    pub deferred_to: Option<String>,
    pub until: Option<String>,
    pub resurface_on_new_head: Option<bool>,
    pub until_head_changes: Option<bool>,
}

/// Why an op was refused.  A closed set: the wire carries [`Self::code`] only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueOpError {
    /// An argument is out of bounds; the detail is a closed word.
    InvalidArgs(&'static str),
    /// No such open PR in the queue's ledger.
    NotFound,
    /// Unhide on a row whose checks are failing or running and that has no
    /// manual state to clear.
    NoEffectOnChecks,
    /// Defer, ignore or hold on a row whose head could not be read: a state
    /// set now could not come back on a new head.
    HeadUnknown,
    /// The change could not be written to disk.  A defer, ignore or hold is
    /// not applied; an unhide holds in memory (the row is shown) until the
    /// daemon restarts.
    NotSaved,
    /// This Mac mirrors the primary's states and the primary did not answer
    /// (no uplink, or no answer in time).  Nothing was applied here.
    PrimaryUnreachable,
    /// This Mac keeps no manual states (a work satellite).
    NotOnThisMac,
    /// The Perri queue is not running here.
    PerriOff,
}

impl QueueOpError {
    pub fn code(&self) -> &'static str {
        match self {
            QueueOpError::InvalidArgs(_) => "invalid_args",
            QueueOpError::NotFound => "not_found",
            QueueOpError::NoEffectOnChecks => "no_effect_on_checks",
            QueueOpError::HeadUnknown => "head_unknown",
            QueueOpError::NotSaved => "not_saved",
            QueueOpError::PrimaryUnreachable => "primary_unreachable",
            QueueOpError::NotOnThisMac => "not_on_this_mac",
            QueueOpError::PerriOff => "perri_off",
        }
    }
}

impl QueueOpError {
    /// The refusal a code on the wire names.  A code this build does not know
    /// is `invalid_args`: the op did not happen.
    pub fn from_code(code: &str) -> Self {
        match code {
            "not_found" => QueueOpError::NotFound,
            "no_effect_on_checks" => QueueOpError::NoEffectOnChecks,
            "head_unknown" => QueueOpError::HeadUnknown,
            "not_saved" => QueueOpError::NotSaved,
            "primary_unreachable" => QueueOpError::PrimaryUnreachable,
            "not_on_this_mac" => QueueOpError::NotOnThisMac,
            "perri_off" => QueueOpError::PerriOff,
            "invalid_args" => QueueOpError::InvalidArgs("primary"),
            _ => QueueOpError::InvalidArgs(UNKNOWN_CODE),
        }
    }

    /// The primary answered with a code this build does not know: not a
    /// definitive answer about the line asked.
    pub fn is_unknown_code(&self) -> bool {
        *self == QueueOpError::InvalidArgs(UNKNOWN_CODE)
    }
}

/// The detail word of an `InvalidArgs` made from a code nobody here knows.
const UNKNOWN_CODE: &str = "unknown_code";

/// What an op did: where the row now sits, the queue's revision after it, and
/// whether anything changed (the same op twice changes nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub row_group: QueueGroup,
    /// This Mac's own queue revision after the op (`curation.revision`).
    /// `None` on a replica: the primary's answer carries the primary's
    /// revision, which is not comparable with this Mac's, so it is not
    /// passed on.  A replica's revision moves when the primary's set arrives.
    pub revision: Option<u64>,
    pub changed: bool,
}

/// What the queue source keeps for the manual states.
pub struct ManualStates {
    pub store: HiddenStore,
    pub audit: AuditLog,
    pub clock: Arc<dyn QueueClock>,
    /// Where the states live.  Only `Home` changes them here: a replica's
    /// store is the primary's set, and a work Mac's is always empty.
    pub mode: StoreMode,
    /// PRs whose entry outlived their place in the ledger and that a probe
    /// found still open: not probed again until they come back.
    pub(crate) probed_absent: HashSet<(String, u64)>,
}

impl Default for ManualStates {
    fn default() -> Self {
        ManualStates::in_memory(Arc::new(SystemClock::new()))
    }
}

impl ManualStates {
    /// The store and audit under `state_root`; the audit is pruned now.
    pub fn load(state_root: &Path, clock: Arc<dyn QueueClock>) -> Self {
        let mut audit = AuditLog::open(state_root);
        audit.prune(clock.now());
        ManualStates {
            store: HiddenStore::load(state_root),
            audit,
            clock,
            mode: StoreMode::Home,
            probed_absent: HashSet::new(),
        }
    }

    /// The store for a daemon in `mode`.  A replica reads no holds file and
    /// keeps only its import marker; a work Mac keeps nothing.
    pub fn for_mode(mode: StoreMode, state_root: &Path, clock: Arc<dyn QueueClock>) -> Self {
        match mode {
            StoreMode::Home | StoreMode::Unknown => ManualStates::load(state_root, clock),
            StoreMode::Replica => ManualStates {
                store: HiddenStore::mirror(state_root),
                mode,
                ..ManualStates::in_memory(clock)
            },
            StoreMode::Off => ManualStates {
                mode,
                ..ManualStates::in_memory(clock)
            },
        }
    }

    /// In memory only: tests, and a daemon with no state root.
    pub fn in_memory(clock: Arc<dyn QueueClock>) -> Self {
        ManualStates {
            store: HiddenStore::in_memory(),
            audit: AuditLog::in_memory(),
            clock,
            mode: StoreMode::Home,
            probed_absent: HashSet::new(),
        }
    }

    /// Write `entry` as the PR's state, auditing `set` or `changed`, and
    /// auditing anything the store retired to make room.  When the file cannot
    /// be written nothing changes, in memory or in the audit: `NotSaved`.
    pub fn put(&mut self, entry: HiddenEntry) -> Result<(), QueueOpError> {
        let now = self.clock.now();
        let event = if self.store.get(&entry.repo, entry.number).is_some() {
            AuditEvent::Changed
        } else {
            AuditEvent::Set
        };
        let line = AuditEntry::about(now, event, &entry);
        let before = self.store.entries().to_vec();
        let revision_before = self.store.store_revision();
        let outcome = self.store.put(entry);
        if !outcome.saved {
            self.store.restore(before);
            self.store.set_store_revision(revision_before);
            return Err(QueueOpError::NotSaved);
        }
        self.audit.append(&line);
        for gone in &outcome.retired {
            self.audit.append(
                &AuditEntry::about(now, AuditEvent::Retired, gone).with_cause(AuditCause::Capacity),
            );
        }
        Ok(())
    }

    /// Clear the PR's state, auditing `event` (and `cause`).  Clearing shows
    /// the row, so it holds in memory even when the file cannot be written.
    pub fn clear(
        &mut self,
        repo: &str,
        number: u64,
        event: AuditEvent,
        cause: Option<AuditCause>,
    ) -> Option<HiddenEntry> {
        let gone = self.store.remove(repo, number)?.entry;
        let mut line = AuditEntry::about(self.clock.now(), event, &gone);
        line.cause = cause;
        self.audit.append(&line);
        Some(gone)
    }
}

/// What the ledger says about the row an op names.
#[derive(Debug, Clone)]
pub struct RowView {
    /// Where the automatic rules alone put it.
    pub auto: QueueGroup,
    /// Where it shows now, manual states folded in.
    pub shown: QueueGroup,
    pub head_sha: String,
    /// The version a dependabot bump moves to, when one can be read.
    pub target_version: Option<String>,
}

/// Apply `op` to the store, given the row (`None`: not an open PR in the
/// ledger).  Returns whether the store changed.  Every argument is checked
/// first; nothing is written on a refusal.
pub fn decide(
    manual: &mut ManualStates,
    op: &QueueOp,
    actor: &SetBy,
    row: Option<&RowView>,
) -> Result<bool, QueueOpError> {
    let (repo, number) = op.pr();
    validate::pr(repo, number)?;
    let clock = Arc::clone(&manual.clock);
    let parse_until = |until: &Option<String>| {
        until
            .as_deref()
            .map(|u| validate::until(u, clock.as_ref()))
            .transpose()
    };
    // Arguments first: a bad op is `invalid_args` whether or not the PR is open.
    let wanted = match op {
        QueueOp::Defer {
            reason,
            deferred_to,
            until,
            resurface_on_new_head,
            ..
        } => {
            let reason = validate::reason(reason)?;
            let deferred_to = deferred_to
                .as_deref()
                .map(validate::deferred_to)
                .transpose()?;
            let until_at = parse_until(until)?;
            Some(Wanted {
                state: ManualState::Deferred,
                reason,
                deferred_to,
                until: until_at,
                until_given: until.is_some(),
                resurface_on_new_head: resurface_on_new_head.unwrap_or(true),
            })
        }
        QueueOp::Ignore {
            reason,
            until,
            until_head_changes,
            ..
        } => Some(Wanted {
            state: ManualState::Ignored,
            reason: validate::reason(reason)?,
            deferred_to: None,
            until: parse_until(until)?,
            until_given: true,
            resurface_on_new_head: until_head_changes.unwrap_or(true),
        }),
        QueueOp::Hold { reason, until, .. } => Some(Wanted {
            state: ManualState::Held,
            reason: validate::reason(reason)?,
            deferred_to: None,
            until: parse_until(until)?,
            until_given: true,
            resurface_on_new_head: false,
        }),
        QueueOp::Unhide { .. } => None,
    };
    let row = row.ok_or(QueueOpError::NotFound)?;
    let existing = manual.store.get(repo, number).cloned();

    let Some(wanted) = wanted else {
        return unhide(manual, repo, number, actor, row, existing);
    };
    // A state set on an unknown head could never come back on a new one.
    if row.head_sha.is_empty() {
        return Err(QueueOpError::HeadUnknown);
    }

    // The same values again change nothing.  A defer with no `until` keeps
    // the one it has.
    if let Some(e) = &existing {
        let same = e.state == wanted.state
            && e.reason == wanted.reason
            && e.deferred_to == wanted.deferred_to
            && e.resurface_on_new_head == wanted.resurface_on_new_head
            && e.set_by == *actor
            && (e.until == wanted.until || !wanted.until_given);
        if same {
            return Ok(false);
        }
    }
    let until = match (wanted.state, wanted.until) {
        (_, Some(u)) => Some(u),
        (ManualState::Deferred, None) => Some(validate::default_defer_until(clock.as_ref())),
        _ => None,
    };
    let target_version = (wanted.state == ManualState::Held)
        .then(|| row.target_version.clone())
        .flatten();
    manual.put(HiddenEntry {
        repo: repo.to_owned(),
        number,
        state: wanted.state,
        reason: wanted.reason,
        deferred_to: wanted.deferred_to,
        set_by: actor.clone(),
        set_at: clock.now(),
        head_sha: row.head_sha.clone(),
        until,
        resurface_on_new_head: wanted.resurface_on_new_head,
        target_version,
    })?;
    Ok(true)
}

struct Wanted {
    state: ManualState,
    reason: String,
    deferred_to: Option<String>,
    until: Option<chrono::DateTime<chrono::Utc>>,
    /// The caller named an `until` (for a defer, an absent one is the default).
    until_given: bool,
    resurface_on_new_head: bool,
}

/// "Show in Needs you": clear a manual state, and for a row the rules put in
/// `awaiting_author`, keep it in Needs you until the head changes.  On a row
/// whose checks are not ready it clears a manual state (the checks rule then
/// places the row) and otherwise has no effect.  A rule hold re-applies (the
/// answer's group says so).  An unhide shows the row, so it holds in memory
/// even when the file cannot be written; the answer is then `not_saved`.
fn unhide(
    manual: &mut ManualStates,
    repo: &str,
    number: u64,
    actor: &SetBy,
    row: &RowView,
    existing: Option<HiddenEntry>,
) -> Result<bool, QueueOpError> {
    let hides = existing.as_ref().is_some_and(|e| {
        matches!(
            e.state,
            ManualState::Deferred | ManualState::Ignored | ManualState::Held
        )
    });
    if row.shown == QueueGroup::CiNotReady && !hides {
        return Err(QueueOpError::NoEffectOnChecks);
    }
    let shown_by_hand = (row.auto == QueueGroup::AwaitingAuthor).then(|| HiddenEntry {
        repo: repo.to_owned(),
        number,
        state: ManualState::ShownByHand,
        reason: String::new(),
        deferred_to: None,
        set_by: actor.clone(),
        set_at: manual.clock.now(),
        head_sha: row.head_sha.clone(),
        until: None,
        resurface_on_new_head: true,
        target_version: None,
    });
    let saved = match (existing, shown_by_hand) {
        (Some(e), _) if e.state == ManualState::ShownByHand && e.head_sha == row.head_sha => {
            return Ok(false);
        }
        (Some(e), by_hand) => {
            let saved = match by_hand {
                Some(by_hand) => manual.store.put(by_hand).saved,
                None => manual.store.remove(repo, number).is_none_or(|r| r.saved),
            };
            audit_unhidden(manual, &e, actor);
            saved
        }
        (None, Some(by_hand)) => {
            audit_unhidden(manual, &by_hand, actor);
            manual.store.put(by_hand).saved
        }
        (None, None) => return Ok(false),
    };
    if saved {
        Ok(true)
    } else {
        Err(QueueOpError::NotSaved)
    }
}

/// Audit an unhide of `about`, attributed to `actor` (not to whoever set it).
fn audit_unhidden(manual: &mut ManualStates, about: &HiddenEntry, actor: &SetBy) {
    let mut line = AuditEntry::about(manual.clock.now(), AuditEvent::Unhidden, about);
    line.set_by = Some(actor.clone());
    manual.audit.append(&line);
}

// ── the handle ────────────────────────────────────────────────────────────────

/// A request to the queue source's run loop.
pub enum Command {
    Apply {
        op: QueueOp,
        actor: SetBy,
        reply: oneshot::Sender<Result<Applied, QueueOpError>>,
    },
    History {
        repo: String,
        number: u64,
        reply: oneshot::Sender<Result<Vec<AuditEntry>, QueueOpError>>,
    },
    /// A replica: the primary's whole set, as it stands.  Replaces the
    /// mirror and re-renders.
    Sync {
        store_revision: u64,
        entries: Vec<HiddenEntry>,
    },
    /// A replica: the uplink has been down past the grace period.  Drops the
    /// mirror and re-renders, so no row stays hidden on out-of-date states.
    MirrorLost,
}

/// What a `Home` daemon offers its personal satellites: the set and its
/// change counter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HiddenSync {
    pub store_revision: u64,
    pub entries: Arc<Vec<HiddenEntry>>,
    /// The run loop has published at least once.  Until then the set is not
    /// real, and a satellite that connects first is sent nothing (not an
    /// empty set it would take for the operator's).
    pub published: bool,
}

/// A replica's request to the primary.
#[derive(Debug, Clone)]
pub enum ReplicaRequest {
    Write {
        request_id: String,
        op: QueueOp,
        actor: SetBy,
    },
    History {
        request_id: String,
        repo: String,
        number: u64,
    },
}

/// The primary's answer to a [`ReplicaRequest`].
#[derive(Debug, Clone)]
pub enum ReplicaAnswer {
    Write {
        outcome: String,
        revision: Option<u64>,
        group: Option<QueueGroup>,
    },
    History {
        outcome: String,
        entries: Vec<AuditEntry>,
    },
}

/// The way up to the primary (the satellite's uplink).
pub trait PrimaryLink: Send + Sync {
    /// Queue `request` on the uplink.  `false` when there is no uplink.
    fn send(&self, request: ReplicaRequest) -> bool;
}

/// A replica's requests in flight, and the uplink they go up.
#[derive(Default)]
pub struct ReplicaLink {
    link: OnceLock<Arc<dyn PrimaryLink>>,
    pending: Mutex<HashMap<String, oneshot::Sender<ReplicaAnswer>>>,
    next: AtomicU64,
}

impl ReplicaLink {
    /// Where requests go.  The first call wins; later ones are ignored.
    pub fn attach(&self, link: Arc<dyn PrimaryLink>) {
        let _ = self.link.set(link);
    }

    /// An answer arrived on the uplink.  An id nobody waits for (it timed
    /// out, or never was ours) is dropped.
    pub fn answer(&self, request_id: &str, answer: ReplicaAnswer) {
        if let Some(waiting) = self.pending.lock().unwrap().remove(request_id) {
            let _ = waiting.send(answer);
        }
    }

    /// The uplink dropped: everything still waiting fails now, not at the
    /// timeout.
    pub fn link_down(&self) {
        self.pending.lock().unwrap().clear();
    }

    async fn ask(
        &self,
        build: impl FnOnce(String) -> ReplicaRequest,
    ) -> Result<ReplicaAnswer, QueueOpError> {
        let id = format!("h{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let (reply, answer) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), reply);
        let sent = self
            .link
            .get()
            .is_some_and(|link| link.send(build(id.clone())));
        if !sent {
            self.pending.lock().unwrap().remove(&id);
            return Err(QueueOpError::PrimaryUnreachable);
        }
        match tokio::time::timeout(REPLICA_TIMEOUT, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => {
                self.pending.lock().unwrap().remove(&id);
                Err(QueueOpError::PrimaryUnreachable)
            }
        }
    }

    /// Send a write up and wait for the primary's verdict.
    pub async fn write(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        let answer = self
            .ask(|request_id| ReplicaRequest::Write {
                request_id,
                op,
                actor,
            })
            .await?;
        match answer {
            ReplicaAnswer::Write {
                outcome,
                revision: _,
                group,
            } if outcome == "ok" => Ok(Applied {
                row_group: group.unwrap_or_default(),
                revision: None,
                changed: true,
            }),
            ReplicaAnswer::Write { outcome, .. } | ReplicaAnswer::History { outcome, .. } => {
                Err(QueueOpError::from_code(&outcome))
            }
        }
    }

    /// Read a PR's history from the primary.
    pub async fn history(&self, repo: &str, number: u64) -> Result<Vec<AuditEntry>, QueueOpError> {
        let answer = self
            .ask(|request_id| ReplicaRequest::History {
                request_id,
                repo: repo.to_owned(),
                number,
            })
            .await?;
        match answer {
            ReplicaAnswer::History { outcome, entries } if outcome == "ok" => Ok(entries),
            ReplicaAnswer::History { outcome, .. } | ReplicaAnswer::Write { outcome, .. } => {
                Err(QueueOpError::from_code(&outcome))
            }
        }
    }
}

/// The way in for every caller (the Mac verb now; MCP and the device Act
/// later).  Clonable; every clone talks to the same run loop.
#[derive(Clone)]
pub struct HiddenStoreHandle {
    tx: mpsc::UnboundedSender<Command>,
    entries: Arc<RwLock<Arc<Vec<HiddenEntry>>>>,
    operator_label: String,
    mode: StoreMode,
    replica: Arc<ReplicaLink>,
    sync: Arc<watch::Sender<HiddenSync>>,
    /// Moves on every reconnect and every set received: a grace timer that
    /// finds it moved did not run out.
    link_epoch: Arc<AtomicU64>,
}

/// The run loop's end of a [`HiddenStoreHandle`].
pub struct HandleReceiver {
    rx: mpsc::UnboundedReceiver<Command>,
    entries: Arc<RwLock<Arc<Vec<HiddenEntry>>>>,
    mode: StoreMode,
    replica: Arc<ReplicaLink>,
    sync: Arc<watch::Sender<HiddenSync>>,
}

impl HiddenStoreHandle {
    /// A `Home` handle and the run loop's receiver.  `operator_label` is this
    /// Mac's name, recorded as who set a state from the Mac app.
    pub fn channel(operator_label: &str) -> (HiddenStoreHandle, HandleReceiver) {
        Self::channel_for(operator_label, StoreMode::Home)
    }

    /// A handle in `mode` and the run loop's receiver.
    pub fn channel_for(
        operator_label: &str,
        mode: StoreMode,
    ) -> (HiddenStoreHandle, HandleReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        let entries = Arc::new(RwLock::new(Arc::new(Vec::new())));
        let replica = Arc::new(ReplicaLink::default());
        let (sync, _) = watch::channel(HiddenSync::default());
        let sync = Arc::new(sync);
        (
            HiddenStoreHandle {
                tx,
                entries: Arc::clone(&entries),
                operator_label: operator_label.to_owned(),
                mode,
                replica: Arc::clone(&replica),
                sync: Arc::clone(&sync),
                link_epoch: Arc::new(AtomicU64::new(0)),
            },
            HandleReceiver {
                rx,
                entries,
                mode,
                replica,
                sync,
            },
        )
    }

    /// Apply `op` as `actor`.  `perri_off` when the queue is not running.
    pub async fn apply(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        match self.mode {
            StoreMode::Off => return Err(QueueOpError::NotOnThisMac),
            StoreMode::Replica => return self.replica.write(op, actor).await,
            StoreMode::Home | StoreMode::Unknown => {}
        }
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Command::Apply { op, actor, reply })
            .map_err(|_| QueueOpError::PerriOff)?;
        answer.await.map_err(|_| QueueOpError::PerriOff)?
    }

    /// The PR's audit history, newest first, at most 50.
    pub async fn history(&self, repo: &str, number: u64) -> Result<Vec<AuditEntry>, QueueOpError> {
        validate::pr(repo, number)?;
        match self.mode {
            StoreMode::Off => return Err(QueueOpError::NotOnThisMac),
            StoreMode::Replica => return self.replica.history(repo, number).await,
            StoreMode::Home | StoreMode::Unknown => {}
        }
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Command::History {
                repo: repo.to_owned(),
                number,
                reply,
            })
            .map_err(|_| QueueOpError::PerriOff)?;
        answer.await.map_err(|_| QueueOpError::PerriOff)?
    }

    /// Every entry as of the last change (on a replica, the last set the
    /// primary sent; on a work Mac, none).
    pub fn snapshot(&self) -> Arc<Vec<HiddenEntry>> {
        Arc::clone(&self.entries.read().unwrap())
    }

    /// This Mac's name, for `SetBy::operator`.
    pub fn operator_label(&self) -> &str {
        &self.operator_label
    }

    pub fn mode(&self) -> StoreMode {
        self.mode
    }

    /// A replica's requests in flight; the uplink code attaches the way up
    /// and delivers the primary's answers here.
    pub fn replica_link(&self) -> &Arc<ReplicaLink> {
        &self.replica
    }

    /// The set a `Home` daemon offers its personal satellites, and a signal
    /// when it changes.  `None` for any other mode: a replica or a work Mac
    /// never offers states to anyone.
    pub fn subscribe_sync(&self) -> Option<watch::Receiver<HiddenSync>> {
        (self.mode == StoreMode::Home).then(|| self.sync.subscribe())
    }

    /// A replica: the uplink went down.  After `grace` with no reconnect the
    /// mirror is dropped, so no row stays hidden on states that may be out of
    /// date (a quick reconnect never shows a flicker).  Needs a tokio runtime.
    pub fn link_lost(&self, grace: Duration) {
        if self.mode != StoreMode::Replica {
            return;
        }
        let epoch = self.link_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let (current, tx) = (Arc::clone(&self.link_epoch), self.tx.clone());
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            if current.load(Ordering::SeqCst) == epoch {
                let _ = tx.send(Command::MirrorLost);
            }
        });
    }

    /// A replica: the uplink is back; a pending grace timer is cancelled.
    pub fn link_restored(&self) {
        self.link_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// A replica: the primary sent its set.  Handled by the run loop (which
    /// re-renders), so a `PerriState` after this carries the new set.  A
    /// daemon in any other mode ignores it.
    pub fn deliver_sync(&self, store_revision: u64, entries: Vec<HiddenEntry>) {
        if self.mode != StoreMode::Replica {
            return;
        }
        self.link_restored();
        let _ = self.tx.send(Command::Sync {
            store_revision,
            entries,
        });
    }
}

impl HandleReceiver {
    pub async fn recv(&mut self) -> Option<Command> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> Option<Command> {
        self.rx.try_recv().ok()
    }

    pub fn mode(&self) -> StoreMode {
        self.mode
    }

    /// A replica's way up to the primary (the import goes through it).
    pub fn replica_link(&self) -> &Arc<ReplicaLink> {
        &self.replica
    }

    /// Publish the store's entries for [`HiddenStoreHandle::snapshot`], and
    /// (in `Home` mode) offer the set to the personal satellites when it has
    /// changed.
    pub fn publish(&self, store: &HiddenStore) {
        let entries = store.entries();
        *self.entries.write().unwrap() = Arc::new(entries.to_vec());
        if self.mode != StoreMode::Home {
            return;
        }
        let store_revision = store.store_revision();
        self.sync.send_if_modified(|cur| {
            if cur.published
                && cur.store_revision == store_revision
                && cur.entries.as_slice() == entries
            {
                return false;
            }
            *cur = HiddenSync {
                store_revision,
                entries: Arc::new(entries.to_vec()),
                published: true,
            };
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::perri_curation::{ManualState, SetByKind};

    const REPO: &str = "example-org/app";

    fn hold(number: u64, reason: &str) -> QueueOp {
        QueueOp::Hold {
            repo: REPO.into(),
            number,
            reason: reason.into(),
            until: None,
        }
    }

    fn entry(number: u64) -> HiddenEntry {
        HiddenEntry {
            repo: REPO.into(),
            number,
            state: ManualState::Held,
            reason: "parked".into(),
            deferred_to: None,
            set_by: SetBy::operator("example-primary"),
            set_at: "2026-12-15T08:00:00Z".parse().unwrap(),
            head_sha: format!("sha-{number}"),
            until: None,
            resurface_on_new_head: false,
            target_version: None,
        }
    }

    /// A way up that remembers what it is sent.  `up: false` is no uplink.
    struct FakeLink {
        up: bool,
        sent: Mutex<Vec<ReplicaRequest>>,
    }

    impl FakeLink {
        fn new(up: bool) -> Arc<Self> {
            Arc::new(FakeLink {
                up,
                sent: Mutex::new(Vec::new()),
            })
        }

        /// Wait until `n` requests have gone up, and return the id of the last.
        async fn id_of_request(&self, n: usize) -> String {
            loop {
                if let Some(r) = self.sent.lock().unwrap().get(n - 1) {
                    return match r {
                        ReplicaRequest::Write { request_id, .. }
                        | ReplicaRequest::History { request_id, .. } => request_id.clone(),
                    };
                }
                tokio::task::yield_now().await;
            }
        }
    }

    impl PrimaryLink for FakeLink {
        fn send(&self, request: ReplicaRequest) -> bool {
            if self.up {
                self.sent.lock().unwrap().push(request);
            }
            self.up
        }
    }

    fn replica(link: Option<&Arc<FakeLink>>) -> (HiddenStoreHandle, HandleReceiver) {
        let (handle, rx) = HiddenStoreHandle::channel_for("example-satellite", StoreMode::Replica);
        if let Some(link) = link {
            let way: Arc<dyn PrimaryLink> = link.clone();
            handle.replica_link().attach(way);
        }
        (handle, rx)
    }

    fn ok_write(revision: u64, group: QueueGroup) -> ReplicaAnswer {
        ReplicaAnswer::Write {
            outcome: "ok".into(),
            revision: Some(revision),
            group: Some(group),
        }
    }

    fn write_answer(outcome: &str) -> ReplicaAnswer {
        ReplicaAnswer::Write {
            outcome: outcome.into(),
            revision: None,
            group: None,
        }
    }

    // ── the closed set of refusals ───────────────────────────────────────────

    #[test]
    fn every_refusal_code_names_its_refusal_again() {
        for e in [
            QueueOpError::NotFound,
            QueueOpError::NoEffectOnChecks,
            QueueOpError::HeadUnknown,
            QueueOpError::NotSaved,
            QueueOpError::PrimaryUnreachable,
            QueueOpError::NotOnThisMac,
            QueueOpError::PerriOff,
        ] {
            assert_eq!(QueueOpError::from_code(e.code()), e, "{}", e.code());
        }
        // Bad arguments keep their code (the detail word is the primary's own).
        assert_eq!(
            QueueOpError::from_code("invalid_args").code(),
            "invalid_args"
        );
    }

    #[test]
    fn a_code_this_build_does_not_know_is_a_refusal_not_a_success() {
        for word in ["", "ok", "teleported", "NOT_FOUND", "not found"] {
            assert_eq!(
                QueueOpError::from_code(word).code(),
                "invalid_args",
                "{word:?}"
            );
        }
    }

    // ── what an op looks like on the uplink ─────────────────────────────────

    #[test]
    fn a_defer_carries_all_its_arguments_up() {
        let op = QueueOp::Defer {
            repo: REPO.into(),
            number: 102,
            reason: "ask dave".into(),
            deferred_to: Some("dave".into()),
            until: Some("2026-12-22".into()),
            resurface_on_new_head: Some(false),
        };
        let w = op.to_wire();
        assert_eq!(w.op, PerriQueueVerb::Defer);
        assert_eq!((w.repo.as_str(), w.number), (REPO, 102));
        assert_eq!(w.reason.as_deref(), Some("ask dave"));
        assert_eq!(w.deferred_to.as_deref(), Some("dave"));
        assert_eq!(w.until.as_deref(), Some("2026-12-22"));
        assert_eq!(w.resurface_on_new_head, Some(false));
        assert_eq!(w.until_head_changes, None);
    }

    #[test]
    fn an_ignore_a_hold_and_an_unhide_carry_only_their_own_arguments_up() {
        let w = QueueOp::Ignore {
            repo: REPO.into(),
            number: 5,
            reason: "not mine".into(),
            until: Some("2026-12-22".into()),
            until_head_changes: Some(true),
        }
        .to_wire();
        assert_eq!(w.op, PerriQueueVerb::Ignore);
        assert_eq!(w.reason.as_deref(), Some("not mine"));
        assert_eq!(w.until.as_deref(), Some("2026-12-22"));
        assert_eq!(w.until_head_changes, Some(true));
        assert_eq!((w.deferred_to, w.resurface_on_new_head), (None, None));

        let w = QueueOp::Hold {
            repo: REPO.into(),
            number: 6,
            reason: "parked".into(),
            until: None,
        }
        .to_wire();
        assert_eq!(w.op, PerriQueueVerb::Hold);
        assert_eq!((w.number, w.reason.as_deref()), (6, Some("parked")));
        assert_eq!(
            (
                w.deferred_to,
                w.until,
                w.resurface_on_new_head,
                w.until_head_changes
            ),
            (None, None, None, None)
        );

        let w = QueueOp::Unhide {
            repo: REPO.into(),
            number: 7,
        }
        .to_wire();
        assert_eq!(w.op, PerriQueueVerb::Unhide);
        assert_eq!((w.repo.as_str(), w.number), (REPO, 7));
        assert_eq!(w.reason, None);
        assert_eq!(w.until, None);
    }

    // ── a work Mac: no manual states ─────────────────────────────────────────

    #[test]
    fn a_work_mac_refuses_every_op_and_every_history_read_and_asks_the_run_loop_nothing() {
        let (handle, mut rx) = HiddenStoreHandle::channel_for("kobe", StoreMode::Off);
        assert_eq!(handle.mode(), StoreMode::Off);
        let actor = SetBy::operator("kobe");
        tokio_test_block(async {
            for op in [
                hold(1, "parked"),
                QueueOp::Unhide {
                    repo: REPO.into(),
                    number: 1,
                },
                QueueOp::Ignore {
                    repo: REPO.into(),
                    number: 1,
                    reason: "no".into(),
                    until: None,
                    until_head_changes: None,
                },
            ] {
                assert_eq!(
                    handle.apply(op, actor.clone()).await,
                    Err(QueueOpError::NotOnThisMac)
                );
            }
            assert_eq!(
                handle.history(REPO, 1).await,
                Err(QueueOpError::NotOnThisMac)
            );
        });
        assert!(rx.try_recv().is_none(), "nothing reached the run loop");
        assert!(handle.snapshot().is_empty());
        assert!(
            handle.subscribe_sync().is_none(),
            "a work Mac offers nothing"
        );
        // A set sent to a work Mac is ignored.
        handle.deliver_sync(3, vec![entry(1)]);
        assert!(rx.try_recv().is_none());
    }

    /// Run `fut` to completion on a throwaway runtime (for a plain `#[test]`).
    fn tokio_test_block<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    // ── a personal satellite: writes go up ───────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_replica_with_no_uplink_says_primary_unreachable_and_applies_nothing() {
        let (handle, mut rx) = replica(None);
        let actor = SetBy::operator("example-satellite");
        assert_eq!(
            handle.apply(hold(1, "parked"), actor).await,
            Err(QueueOpError::PrimaryUnreachable)
        );
        assert_eq!(
            handle.history(REPO, 1).await,
            Err(QueueOpError::PrimaryUnreachable)
        );
        assert!(rx.try_recv().is_none(), "nothing reached the run loop");
        assert!(handle.snapshot().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_replica_with_an_uplink_that_refuses_the_frame_says_primary_unreachable_at_once() {
        let link = FakeLink::new(false);
        let (handle, _rx) = replica(Some(&link));
        let started = tokio::time::Instant::now();
        assert_eq!(
            handle.apply(hold(1, "parked"), SetBy::operator("x")).await,
            Err(QueueOpError::PrimaryUnreachable)
        );
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "no wait for a send that failed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_replica_write_goes_up_as_given_and_the_primarys_ok_is_the_answer_with_nothing_applied_here(
    ) {
        let link = FakeLink::new(true);
        let (handle, mut rx) = replica(Some(&link));
        let actor = SetBy::perri("focus-7");
        let write = handle.apply(hold(102, "parked"), actor.clone());
        let primary = async {
            let id = link.id_of_request(1).await;
            handle
                .replica_link()
                .answer(&id, ok_write(7, QueueGroup::Held));
        };
        let (applied, ()) = tokio::join!(write, primary);
        assert_eq!(
            applied,
            Ok(Applied {
                row_group: QueueGroup::Held,
                revision: None,
                changed: true
            })
        );
        let sent = link.sent.lock().unwrap();
        match &sent[0] {
            ReplicaRequest::Write {
                request_id,
                op,
                actor: sent,
            } => {
                assert!(!request_id.is_empty());
                assert_eq!(*op, hold(102, "parked"));
                assert_eq!(sent.kind, SetByKind::Perri);
                assert_eq!(sent.label, "focus-7");
                assert_eq!(sent.via, None, "the primary says which satellite");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            rx.try_recv().is_none(),
            "the replica applied nothing itself"
        );
        assert!(
            handle.snapshot().is_empty(),
            "the set changes when the primary sends it, not when it says ok"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_primarys_refusal_of_a_write_comes_back_as_that_refusal() {
        for (word, want) in [
            ("not_found", QueueOpError::NotFound),
            ("no_effect_on_checks", QueueOpError::NoEffectOnChecks),
            ("head_unknown", QueueOpError::HeadUnknown),
            ("not_saved", QueueOpError::NotSaved),
            ("not_on_this_mac", QueueOpError::NotOnThisMac),
            ("perri_off", QueueOpError::PerriOff),
        ] {
            let link = FakeLink::new(true);
            let (handle, _rx) = replica(Some(&link));
            let write = handle.apply(hold(1, "parked"), SetBy::operator("x"));
            let primary = async {
                let id = link.id_of_request(1).await;
                handle.replica_link().answer(&id, write_answer(word));
            };
            let (got, ()) = tokio::join!(write, primary);
            assert_eq!(got, Err(want), "{word}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_is_not_ok_and_not_a_known_word_is_a_refusal_not_a_success() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        let write = handle.apply(hold(1, "parked"), SetBy::operator("x"));
        let primary = async {
            let id = link.id_of_request(1).await;
            handle.replica_link().answer(&id, write_answer("OK"));
        };
        let (got, ()) = tokio::join!(write, primary);
        assert_eq!(got.unwrap_err().code(), "invalid_args");
    }

    #[tokio::test(start_paused = true)]
    async fn a_replica_history_read_goes_up_and_returns_the_primarys_entries() {
        use crate::data::perri_curation::audit::AuditEvent;
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        let read = handle.history(REPO, 102);
        let primary = async {
            let id = link.id_of_request(1).await;
            let line = AuditEntry::about(
                "2026-12-15T08:00:00Z".parse().unwrap(),
                AuditEvent::Set,
                &entry(102),
            );
            handle.replica_link().answer(
                &id,
                ReplicaAnswer::History {
                    outcome: "ok".into(),
                    entries: vec![line],
                },
            );
        };
        let (entries, ()) = tokio::join!(read, primary);
        let entries = entries.expect("the primary's history");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].number, 102);
        let sent = link.sent.lock().unwrap();
        match &sent[0] {
            ReplicaRequest::History { repo, number, .. } => {
                assert_eq!((repo.as_str(), *number), (REPO, 102));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_history_read_with_a_bad_pr_reference_is_refused_before_anything_goes_up() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        let err = handle.history("not a repo", 0).await.unwrap_err();
        assert_eq!(err.code(), "invalid_args");
        assert!(link.sent.lock().unwrap().is_empty());
    }

    // ── the five-second wait ─────────────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_write_the_primary_never_answers_fails_at_five_seconds_and_not_before() {
        assert_eq!(REPLICA_TIMEOUT, Duration::from_secs(5));
        let link = FakeLink::new(true);
        let (handle, mut rx) = replica(Some(&link));
        let h = handle.clone();
        let started = tokio::time::Instant::now();
        let waiting =
            tokio::spawn(async move { h.apply(hold(1, "parked"), SetBy::operator("x")).await });
        link.id_of_request(1).await;

        tokio::time::advance(Duration::from_millis(4999)).await;
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "still waiting at 4.999 s");

        tokio::time::advance(Duration::from_millis(2)).await;
        let result = waiting.await.unwrap();
        assert_eq!(result, Err(QueueOpError::PrimaryUnreachable));
        assert!(started.elapsed() >= REPLICA_TIMEOUT);
        assert!(rx.try_recv().is_none() && handle.snapshot().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_history_read_the_primary_never_answers_also_fails_at_five_seconds() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        let started = tokio::time::Instant::now();
        let got = handle.history(REPO, 1).await;
        assert_eq!(got, Err(QueueOpError::PrimaryUnreachable));
        assert_eq!(started.elapsed(), REPLICA_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_comes_after_the_timeout_neither_panics_nor_answers_a_later_request() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        assert_eq!(
            handle.apply(hold(1, "first"), SetBy::operator("x")).await,
            Err(QueueOpError::PrimaryUnreachable)
        );
        let late_id = link.id_of_request(1).await;

        // A second request; the first one's late answer must not complete it.
        let second = handle.apply(hold(2, "second"), SetBy::operator("x"));
        let primary = async {
            let id = link.id_of_request(2).await;
            assert_ne!(id, late_id, "each request has its own id");
            handle
                .replica_link()
                .answer(&late_id, ok_write(99, QueueGroup::Held));
            handle
                .replica_link()
                .answer("h-nobody-asked", ok_write(98, QueueGroup::Held));
            tokio::time::sleep(Duration::from_millis(10)).await;
            handle
                .replica_link()
                .answer(&id, ok_write(8, QueueGroup::Deferred));
        };
        let (got, ()) = tokio::join!(second, primary);
        assert_eq!(
            got,
            Ok(Applied {
                row_group: QueueGroup::Deferred,
                revision: None,
                changed: true
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_uplink_drops_every_waiting_request_fails_at_once() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        let (a, b) = (handle.clone(), handle.clone());
        let started = tokio::time::Instant::now();
        let write =
            tokio::spawn(async move { a.apply(hold(1, "parked"), SetBy::operator("x")).await });
        let read = tokio::spawn(async move { b.history(REPO, 1).await });
        link.id_of_request(2).await;

        handle.replica_link().link_down();

        assert_eq!(write.await.unwrap(), Err(QueueOpError::PrimaryUnreachable));
        assert_eq!(read.await.unwrap(), Err(QueueOpError::PrimaryUnreachable));
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "failed when the link dropped, not at the timeout"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_that_dropped_does_not_fail_the_next_request_that_goes_up() {
        let link = FakeLink::new(true);
        let (handle, _rx) = replica(Some(&link));
        handle.replica_link().link_down();
        let write = handle.apply(hold(1, "parked"), SetBy::operator("x"));
        let primary = async {
            let id = link.id_of_request(1).await;
            handle
                .replica_link()
                .answer(&id, ok_write(2, QueueGroup::Held));
        };
        let (got, ()) = tokio::join!(write, primary);
        assert_eq!(got.unwrap().revision, None);
    }

    // ── the set a primary offers, and what a replica does with one ───────────

    #[test]
    fn only_a_home_handle_offers_a_set_and_only_a_replica_takes_one() {
        for (mode, offers, takes) in [
            (StoreMode::Home, true, false),
            (StoreMode::Replica, false, true),
            (StoreMode::Off, false, false),
        ] {
            let (handle, mut rx) = HiddenStoreHandle::channel_for("x", mode);
            assert_eq!(handle.subscribe_sync().is_some(), offers, "{mode:?}");
            handle.deliver_sync(4, vec![entry(1)]);
            match rx.try_recv() {
                Some(Command::Sync {
                    store_revision,
                    entries,
                }) => {
                    assert!(takes, "{mode:?} took a set");
                    assert_eq!((store_revision, entries.len()), (4, 1));
                }
                None => assert!(!takes, "{mode:?} ignored a set it should take"),
                Some(_) => panic!("{mode:?}: a command that is not a sync"),
            }
        }
    }

    #[test]
    fn a_home_handle_offers_the_set_once_per_change_and_nothing_when_it_is_the_same() {
        let (handle, rx) = HiddenStoreHandle::channel("example-primary");
        let mut offer = handle.subscribe_sync().expect("a home handle offers a set");
        let mut store = HiddenStore::in_memory();

        // Until the run loop publishes, the set is not real.
        assert!(!offer.borrow().published);
        assert!(!offer.has_changed().unwrap());

        // The first publish is offered even when the set is empty, and says so.
        rx.publish(&store);
        assert!(offer.has_changed().unwrap());
        assert!(offer.borrow_and_update().published);
        rx.publish(&store);
        assert!(!offer.has_changed().unwrap(), "the same empty set again");

        store.put(entry(1));
        rx.publish(&store);
        assert!(offer.has_changed().unwrap());
        let seen = offer.borrow_and_update().clone();
        assert_eq!(seen.store_revision, store.store_revision());
        assert_eq!(seen.entries.len(), 1);
        assert_eq!(handle.snapshot().len(), 1);

        // The same set again is not a change.
        rx.publish(&store);
        assert!(!offer.has_changed().unwrap());

        // A second PR, and the counter moved with it.
        store.put(entry(2));
        rx.publish(&store);
        assert!(offer.has_changed().unwrap());
        let seen2 = offer.borrow_and_update().clone();
        assert!(seen2.store_revision > seen.store_revision);
        assert_eq!(seen2.entries.len(), 2);
    }

    #[test]
    fn a_replica_and_a_work_mac_publish_their_snapshot_and_offer_nothing() {
        for mode in [StoreMode::Replica, StoreMode::Off] {
            let (handle, rx) = HiddenStoreHandle::channel_for("x", mode);
            let mut store = HiddenStore::in_memory();
            store.put(entry(1));
            rx.publish(&store);
            assert_eq!(handle.snapshot().len(), 1, "{mode:?}");
            assert!(handle.subscribe_sync().is_none(), "{mode:?}");
        }
    }

    // ── a replica whose uplink stays down loses its copy of the set ──────────

    const GRACE: Duration = Duration::from_secs(30);

    fn is_mirror_lost(cmd: Option<Command>) -> bool {
        matches!(cmd, Some(Command::MirrorLost))
    }

    #[tokio::test(start_paused = true)]
    async fn a_replica_whose_uplink_stays_down_for_the_grace_period_asks_its_loop_to_drop_the_mirror(
    ) {
        let (handle, mut rx) = replica(None);
        handle.link_lost(GRACE);

        tokio::time::sleep(GRACE - Duration::from_secs(1)).await;
        assert!(rx.try_recv().is_none(), "not before the grace has run out");

        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(is_mirror_lost(rx.try_recv()), "after the grace period");
        assert!(rx.try_recv().is_none(), "asked once");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_inside_the_grace_period_keeps_the_mirror_and_a_later_loss_starts_a_fresh_grace(
    ) {
        let (handle, mut rx) = replica(None);
        handle.link_lost(GRACE);
        tokio::time::sleep(Duration::from_secs(10)).await;
        handle.link_restored();

        tokio::time::sleep(Duration::from_secs(120)).await;
        assert!(rx.try_recv().is_none(), "the reconnect cancelled it");

        // A second outage is judged on its own: a full grace from its start.
        handle.link_lost(GRACE);
        tokio::time::sleep(GRACE - Duration::from_secs(1)).await;
        assert!(rx.try_recv().is_none(), "the earlier outage does not count");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(is_mirror_lost(rx.try_recv()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_set_from_the_primary_inside_the_grace_period_keeps_the_mirror() {
        let (handle, mut rx) = replica(None);
        handle.link_lost(GRACE);
        tokio::time::sleep(Duration::from_secs(10)).await;
        handle.deliver_sync(3, vec![entry(1)]);

        tokio::time::sleep(Duration::from_secs(120)).await;
        match rx.try_recv() {
            Some(Command::Sync {
                store_revision,
                entries,
            }) => assert_eq!((store_revision, entries.len()), (3, 1)),
            _ => panic!("the set is what the loop is given"),
        }
        assert!(rx.try_recv().is_none(), "and the mirror is not dropped");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_replica_ever_drops_a_mirror() {
        for mode in [StoreMode::Home, StoreMode::Off] {
            let (handle, mut rx) = HiddenStoreHandle::channel_for("x", mode);
            handle.link_lost(GRACE);
            tokio::time::sleep(GRACE * 4).await;
            assert!(rx.try_recv().is_none(), "{mode:?}");
        }
    }

    // ── what each mode keeps on disk ─────────────────────────────────────────

    #[test]
    fn a_replica_keeps_only_its_import_marker_and_never_touches_a_holds_file() {
        use crate::data::perri_curation::clock::SystemClock;
        use crate::data::perri_curation::store::{HOLDS_FILE, IMPORT_MARKER_FILE};
        let dir = tempfile::tempdir().unwrap();
        // A holds file left by an earlier life as a primary.
        let mut home = ManualStates::load(dir.path(), Arc::new(SystemClock::new()));
        home.store.put(entry(1));
        let holds = dir.path().join(HOLDS_FILE);
        let holds_before = std::fs::read(&holds).unwrap();

        let mut mirror =
            ManualStates::for_mode(StoreMode::Replica, dir.path(), Arc::new(SystemClock::new()));
        assert_eq!(mirror.mode, StoreMode::Replica);
        assert!(
            mirror.store.entries().is_empty(),
            "the primary's set is not read from disk"
        );
        assert!(!mirror.store.mirror_received());

        mirror.store.replace_mirror(vec![entry(7), entry(8)], 41);
        assert!(mirror.store.mirror_received());
        assert_eq!(mirror.store.store_revision(), 41);
        assert_eq!(mirror.store.entries().len(), 2);
        assert_eq!(
            std::fs::read(&holds).unwrap(),
            holds_before,
            "the holds file is untouched"
        );

        // The marker is the one thing it writes, and it survives a restart.
        assert!(mirror.store.import_done().is_none());
        assert!(mirror
            .store
            .mark_import_done("2026-12-15T09:00:00Z".parse().unwrap(), 2));
        assert!(dir.path().join(IMPORT_MARKER_FILE).exists());
        let again =
            ManualStates::for_mode(StoreMode::Replica, dir.path(), Arc::new(SystemClock::new()));
        assert_eq!(again.store.import_done().unwrap().imported, 2);
        assert_eq!(std::fs::read(&holds).unwrap(), holds_before);
    }

    #[test]
    fn a_work_mac_keeps_nothing_on_disk() {
        use crate::data::perri_curation::clock::SystemClock;
        let dir = tempfile::tempdir().unwrap();
        let off = ManualStates::for_mode(StoreMode::Off, dir.path(), Arc::new(SystemClock::new()));
        assert_eq!(off.mode, StoreMode::Off);
        assert!(off.store.entries().is_empty());
        assert!(off.store.import_done().is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_home_mac_loads_its_states_from_disk_as_before() {
        use crate::data::perri_curation::clock::SystemClock;
        let dir = tempfile::tempdir().unwrap();
        let mut first =
            ManualStates::for_mode(StoreMode::Home, dir.path(), Arc::new(SystemClock::new()));
        assert_eq!(first.mode, StoreMode::Home);
        first.store.put(entry(1));
        let second =
            ManualStates::for_mode(StoreMode::Home, dir.path(), Arc::new(SystemClock::new()));
        assert_eq!(second.store.entries().len(), 1);
        assert_eq!(second.store.store_revision(), first.store.store_revision());
    }
}
