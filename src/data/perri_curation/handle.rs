//! How a manual state is changed: [`QueueOp`] in, [`Applied`] or a closed
//! [`QueueOpError`] out.
//!
//! The queue source owns the ledger and the store, so a [`HiddenStoreHandle`]
//! sends each op to its run loop, which applies it, re-renders the queue (no
//! GitHub read) and answers.  Nothing here writes to GitHub.
//!
//! [`ManualStates`] is what the source keeps: the store, the audit log and the
//! clock.  [`decide`] is the transition itself, given what the ledger says
//! about the row.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, RwLock};

use tokio::sync::{mpsc, oneshot};

use super::audit::{AuditCause, AuditEntry, AuditEvent, AuditLog};
use super::clock::{QueueClock, SystemClock};
use super::store::{HiddenEntry, HiddenStore};
use super::{validate, ManualState, QueueGroup, SetBy};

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
    /// Reserved: the primary that owns the states cannot be reached (Q2b).
    PrimaryUnreachable,
    /// Reserved: the PR's states live on another Mac (Q2b).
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

/// What an op did: where the row now sits, the queue's revision after it, and
/// whether anything changed (the same op twice changes nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub row_group: QueueGroup,
    pub revision: u64,
    pub changed: bool,
}

/// What the queue source keeps for the manual states.
pub struct ManualStates {
    pub store: HiddenStore,
    pub audit: AuditLog,
    pub clock: Arc<dyn QueueClock>,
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
            probed_absent: HashSet::new(),
        }
    }

    /// In memory only: tests, and a daemon with no state root.
    pub fn in_memory(clock: Arc<dyn QueueClock>) -> Self {
        ManualStates {
            store: HiddenStore::in_memory(),
            audit: AuditLog::in_memory(),
            clock,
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
        let outcome = self.store.put(entry);
        if !outcome.saved {
            self.store.restore(before);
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
}

/// The way in for every caller (the Mac verb now; MCP and the device Act
/// later).  Clonable; every clone talks to the same run loop.
#[derive(Clone)]
pub struct HiddenStoreHandle {
    tx: mpsc::UnboundedSender<Command>,
    entries: Arc<RwLock<Arc<Vec<HiddenEntry>>>>,
    operator_label: String,
}

/// The run loop's end of a [`HiddenStoreHandle`].
pub struct HandleReceiver {
    rx: mpsc::UnboundedReceiver<Command>,
    entries: Arc<RwLock<Arc<Vec<HiddenEntry>>>>,
}

impl HiddenStoreHandle {
    /// A handle and the run loop's receiver.  `operator_label` is this Mac's
    /// name, recorded as who set a state from the Mac app.
    pub fn channel(operator_label: &str) -> (HiddenStoreHandle, HandleReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        let entries = Arc::new(RwLock::new(Arc::new(Vec::new())));
        (
            HiddenStoreHandle {
                tx,
                entries: Arc::clone(&entries),
                operator_label: operator_label.to_owned(),
            },
            HandleReceiver { rx, entries },
        )
    }

    /// Apply `op` as `actor`.  `perri_off` when the queue is not running.
    pub async fn apply(&self, op: QueueOp, actor: SetBy) -> Result<Applied, QueueOpError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Command::Apply { op, actor, reply })
            .map_err(|_| QueueOpError::PerriOff)?;
        answer.await.map_err(|_| QueueOpError::PerriOff)?
    }

    /// The PR's audit history, newest first, at most 50.
    pub async fn history(&self, repo: &str, number: u64) -> Result<Vec<AuditEntry>, QueueOpError> {
        validate::pr(repo, number)?;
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

    /// Every entry as of the last change.
    pub fn snapshot(&self) -> Arc<Vec<HiddenEntry>> {
        Arc::clone(&self.entries.read().unwrap())
    }

    /// This Mac's name, for `SetBy::operator`.
    pub fn operator_label(&self) -> &str {
        &self.operator_label
    }
}

impl HandleReceiver {
    pub async fn recv(&mut self) -> Option<Command> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> Option<Command> {
        self.rx.try_recv().ok()
    }

    /// Publish the store's entries for [`HiddenStoreHandle::snapshot`].
    pub fn publish(&self, entries: &[HiddenEntry]) {
        *self.entries.write().unwrap() = Arc::new(entries.to_vec());
    }
}
