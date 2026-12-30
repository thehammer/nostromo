//! Archiving Fred mail: the ledger of messages being archived, the decision to
//! accept, refuse or call duplicate a request, and the service that carries an
//! accepted one out (one move to Archive, one audit entry, published state),
//! and undoes it (one move back to the Inbox).
//!
//! A throttled move (429) is sent again when the wait fits the time left. A
//! move that may have happened is never sent again: the original id is read
//! back instead, in time reserved at the end of the commit window.
//!
//! A move back is different: it is retried until shortly before
//! [`ArchiveTiming::undo_limit`], and one that may have happened is sent again
//! only once a read shows the message has not moved.
//!
//! When nothing can tell whether a message is in the Inbox or the Archive
//! folder, its row comes back and the request is answered and audited as
//! `unconfirmed`. A row is never hidden, and `ok` or "in the Archive folder"
//! never said, on a guess.
//!
//! The service makes the only Graph write here, through
//! [`GraphClient::move_message`]. Graph failures are logged by closed class
//! only.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{oneshot, watch, OnceCell, Semaphore};
use tokio::time::Instant;
use tracing::{error, warn};

use crate::config::{Config, FredAccounts, FredProvider};
use crate::data::fred_archive_audit::{
    self, ArchiveAction, ArchiveAudit, ArchiveOrigin, ArchiveOutcome,
};
use crate::data::fred_archive_overlay::ArchiveOverlay;
use crate::data::fred_mailbox::MailboxItem;
use crate::data::fred_mailbox_native::{shared_graph_client, InboxCandidate, UnavailableGraph};
use crate::data::fred_statusline::StatuslineRefresher;
use crate::data::fred_write_consent::{
    fred_write_consent_service, FredArchiveConsentStatus, FredWriteConsent, IssuedToken,
    WriteTokenError,
};
use crate::data::google_client::encode_segment;
use crate::data::graph_client::{
    GraphClient, GraphHttpError, MoveDestination, MoveError, ThrottleBackoff,
};
use crate::data::http_backoff::BACKOFF_BASE;
use crate::ipc::fred_archive_verbs::{
    install_fred_archive_service, FredArchiveOutcome, FredArchiveReason, FredArchiveRow,
    FredArchiveService, FredArchiveState,
};

/// An undo must be asked for this soon after the archive's commit,
const UNDO_WINDOW_MS: i64 = 5_000;
/// and reach the daemon this soon after that window closes.
const UNDO_GRACE_MS: i64 = 1_000;

/// The limits archiving runs under. The defaults are the production ones.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveTiming {
    /// How long after its commit a move may still be accepted and sent.
    pub commit_window: Duration,
    /// How long an archived entry is kept.
    pub forget_after: Duration,
    /// Moves in flight at once.
    pub max_moves: usize,
    /// How much of the commit window, and of the undo limit, is kept for
    /// reading back a move that may have happened.
    pub check_reserve: Duration,
    /// How long after it is accepted an undo has ended, whatever happens.
    pub undo_limit: Duration,
    /// The first delay between those tries; it grows from there.
    pub retry_base: Duration,
}

impl Default for ArchiveTiming {
    fn default() -> Self {
        Self {
            commit_window: Duration::from_secs(10),
            forget_after: Duration::from_secs(30 * 60),
            max_moves: 2,
            check_reserve: Duration::from_secs(2),
            undo_limit: Duration::from_secs(30),
            retry_base: BACKOFF_BASE,
        }
    }
}

/// How shown ids relate to the Microsoft account's native Graph ids.
enum AccountIds {
    /// Single account: shown ids are native.
    Native,
    /// Shown ids are `<label>:<native id>`.
    Labelled(String),
    /// No Microsoft account: nothing can be archived.
    NoMicrosoft,
}

impl AccountIds {
    fn new(accounts: &FredAccounts) -> Self {
        match accounts {
            FredAccounts::Legacy => Self::Native,
            FredAccounts::Configured(list) => list
                .iter()
                .find(|a| a.provider == FredProvider::Microsoft)
                .map_or(Self::NoMicrosoft, |a| Self::Labelled(a.label.clone())),
        }
    }

    /// The native id behind `shown`, if it belongs to the Microsoft account.
    fn native<'a>(&self, shown: &'a str) -> Option<&'a str> {
        match self {
            Self::Native => Some(shown),
            Self::Labelled(label) => shown.strip_prefix(label.as_str())?.strip_prefix(':'),
            Self::NoMicrosoft => None,
        }
    }

    /// `native` as the pane shows it.
    fn shown(&self, native: &str) -> Option<String> {
        match self {
            Self::Native => Some(native.to_owned()),
            Self::Labelled(label) => Some(format!("{label}:{native}")),
            Self::NoMicrosoft => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerPhase {
    Pending,
    Archived,
    /// Being undone. With no `new_id` yet, the archive is still in flight.
    MovingBack,
    /// Undone: back in the Inbox under `restored_id`.
    Restored,
    /// No longer exists, found out by the archive or by its undo: hidden, and
    /// kept so a repeat stays a no-op.
    Gone,
    /// The undo failed: the message is, or may be, still in the Archive folder.
    LeftInArchive,
}

/// One message being archived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    /// Native Graph id before the move.
    pub original_id: String,
    /// Native Graph id in the Archive folder, once known.
    pub new_id: Option<String>,
    /// Native Graph id back in the Inbox, once restored.
    pub restored_id: Option<String>,
    /// Tells this archive from a later one of the same id.
    serial: u64,
    /// The client's commit time (never later than when it was accepted).
    pub committed_at_ms: i64,
    /// [`ArchiveTiming::commit_window`] after the commit.
    pub deadline: Instant,
    /// Whether the move has been sent to Graph.
    pub move_sent: bool,
    /// Whether a move back has been.
    move_back_sent: bool,
    pub phase: LedgerPhase,
    /// When it was archived or found gone, or its undo ended.
    finished_at: Option<Instant>,
}

impl LedgerEntry {
    /// Move to a phase that starts the clock on forgetting the entry.
    fn finish(&mut self, phase: LedgerPhase) {
        self.phase = phase;
        self.finished_at = Some(Instant::now());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveDecision {
    Accepted,
    /// Already pending, archived, being undone or found gone. Answered `ok` at
    /// once, meaning "already being handled", not "it worked": if the first
    /// request then fails, the published rows say so, not this reply.
    Duplicate,
    Refused(FredArchiveReason),
}

struct Slot {
    entry: LedgerEntry,
    /// An undo waiting for the archive in flight to end.
    waiting: Option<oneshot::Sender<ArchiveEnd>>,
}

type Entries = HashMap<String, Slot>;

/// How an archive move ended. Made only by [`Settlement::into_end`].
#[derive(Debug)]
enum ArchiveEnd {
    /// In the Archive folder, under this id (never empty).
    Moved(String),
    /// Still in the Inbox.
    NotMoved,
    /// The message no longer exists.
    Gone,
    /// In the Archive folder, under an id Graph did not tell.
    IdUnknown,
    /// In the Inbox or the Archive folder: nothing could tell which.
    Unconfirmed,
}

/// What the end of an archive move means for its job.
enum Settled {
    /// An undo got in before anything was sent.
    Cancelled,
    Done,
    /// An undo is waiting to be told.
    Undo(oneshot::Sender<ArchiveEnd>, ArchiveEnd),
}

enum UndoDecision {
    /// With what to audit; the reply is the same whatever the cause.
    Refused(ArchiveOutcome),
    /// Already moving back. Answered `ok` at once, meaning "already being
    /// handled", not "it worked", and not audited: the first undo is.
    InProgress,
    /// Nothing had been sent, so nothing has to move.
    Cancelled,
    /// Archived under an unknown id, so it cannot be moved back.
    LeftInArchive,
    Accepted(u64, UndoFrom),
}

/// Where an accepted undo gets the Archive folder id from.
enum UndoFrom {
    Archived(String),
    InFlight(oneshot::Receiver<ArchiveEnd>),
}

/// How an accepted undo ended.
enum Undone {
    /// Back in the Inbox, under this id.
    Restored(String),
    /// The archive it waited for failed: the message never left the Inbox.
    NeverLeft,
    /// The message no longer exists.
    Gone,
    /// Still in the Archive folder, under this id if known.
    LeftInArchive(Option<String>),
    /// In the Inbox or the Archive folder: nothing could tell which.
    Unconfirmed,
}

/// The entries, keyed by native Graph id.
pub struct ArchiveLedger {
    ids: AccountIds,
    overlay: ArchiveOverlay,
    timing: ArchiveTiming,
    entries: Mutex<Entries>,
    serials: AtomicU64,
    /// The entries as `FredState.archive` carries them. Sent under the
    /// `entries` lock, so it can never lag behind a later change.
    rows: watch::Sender<Vec<FredArchiveRow>>,
}

impl ArchiveLedger {
    pub fn new(accounts: &FredAccounts, overlay: ArchiveOverlay) -> Self {
        Self::with_timing(accounts, overlay, ArchiveTiming::default())
    }

    fn with_timing(
        accounts: &FredAccounts,
        overlay: ArchiveOverlay,
        timing: ArchiveTiming,
    ) -> Self {
        Self {
            ids: AccountIds::new(accounts),
            overlay,
            timing,
            entries: Mutex::default(),
            serials: AtomicU64::new(0),
            rows: watch::channel(Vec::new()).0,
        }
    }

    /// The entries as shown ids and states, updated on every change.
    pub fn subscribe(&self) -> watch::Receiver<Vec<FredArchiveRow>> {
        self.rows.subscribe()
    }

    /// The native id behind a shown id, if it belongs to the Microsoft account.
    pub fn native_id<'a>(&self, shown: &'a str) -> Option<&'a str> {
        self.ids.native(shown)
    }

    /// The shown form of a native id; `None` with no Microsoft account.
    pub fn shown_id(&self, native: &str) -> Option<String> {
        self.ids.shown(native)
    }

    /// Decide on a request to archive `shown_id`, committed by the client at
    /// `committed_at_ms`. `has_write_grant` must describe Nostromo's own write
    /// grant, never a borrowed m365 CLI token.
    pub fn accept(
        &self,
        shown_id: &str,
        committed_at_ms: i64,
        now_ms: i64,
        has_write_grant: bool,
    ) -> ArchiveDecision {
        match self.begin_archive(shown_id, committed_at_ms, now_ms, has_write_grant) {
            Ok(_) => ArchiveDecision::Accepted,
            Err(decision) => decision,
        }
    }

    /// [`accept`](Self::accept), returning the accepted entry as it was made.
    fn begin_archive(
        &self,
        shown_id: &str,
        committed_at_ms: i64,
        now_ms: i64,
        has_write_grant: bool,
    ) -> Result<LedgerEntry, ArchiveDecision> {
        use ArchiveDecision::{Duplicate, Refused};

        let Some(native) = self.native_id(shown_id) else {
            return Err(Refused(FredArchiveReason::NotMicrosoft));
        };
        // Held to the end, so two requests cannot both be accepted.
        let mut entries = self.lock();
        // Before the Inbox check: the raw Inbox may already have dropped it.
        // Only a message restored under its old id can be archived again.
        if entries
            .get(native)
            .is_some_and(|s| s.entry.restored_id.as_deref() != Some(native))
        {
            return Err(Duplicate);
        }
        if !has_write_grant {
            return Err(Refused(FredArchiveReason::NeedsPermission));
        }
        let committed_at_ms = committed_at_ms.min(now_ms);
        let age = Duration::from_millis(now_ms.saturating_sub(committed_at_ms).unsigned_abs());
        let Some(remaining) = self.timing.commit_window.checked_sub(age) else {
            return Err(Refused(FredArchiveReason::InvalidRequest));
        };
        let Some(item) = self.inbox_item(&entries, native) else {
            return Err(Refused(FredArchiveReason::NotInInbox));
        };
        let now = Instant::now();
        // The move has not been sent, so every count read so far includes the
        // message: the overlay's commit is now, not the client's.
        if !self.overlay.begin(item, now.into_std()) {
            return Err(Refused(FredArchiveReason::NotInInbox));
        }
        let entry = LedgerEntry {
            original_id: native.to_owned(),
            new_id: None,
            restored_id: None,
            serial: self.serials.fetch_add(1, Ordering::Relaxed),
            committed_at_ms,
            deadline: now + remaining,
            move_sent: false,
            move_back_sent: false,
            phase: LedgerPhase::Pending,
            finished_at: None,
        };
        entries.insert(
            native.to_owned(),
            Slot {
                entry: entry.clone(),
                waiting: None,
            },
        );
        self.publish(&entries);
        Ok(entry)
    }

    /// `native` as the latest raw Inbox lists it, or as it was restored there
    /// before a poll has listed it.
    fn inbox_item(&self, entries: &Entries, native: &str) -> Option<MailboxItem> {
        let listed = self
            .overlay
            .raw_items()
            .into_iter()
            .find(|i| i.id == native);
        listed.or_else(|| {
            let restored = entries
                .values()
                .find(|s| s.entry.restored_id.as_deref() == Some(native))?;
            let saved = self.overlay.entry(&restored.entry.original_id)?;
            Some(MailboxItem {
                id: native.to_owned(),
                ..saved.item
            })
        })
    }

    /// Decide on a request to undo the archive of `shown_id` and, if accepted,
    /// change the state, all under one lock.
    fn begin_undo(&self, shown_id: &str, requested_at_ms: i64, now_ms: i64) -> UndoDecision {
        use ArchiveOutcome::{UndoAlreadyEnded, UndoNotArchived, UndoWindowClosed};

        let Some(native) = self.native_id(shown_id) else {
            return UndoDecision::Refused(UndoNotArchived);
        };
        let mut entries = self.lock();
        let Some(slot) = entries.get_mut(native) else {
            return UndoDecision::Refused(UndoNotArchived);
        };
        let entry = &slot.entry;
        match entry.phase {
            LedgerPhase::MovingBack => return UndoDecision::InProgress,
            LedgerPhase::Pending | LedgerPhase::Archived => {}
            LedgerPhase::Restored | LedgerPhase::Gone | LedgerPhase::LeftInArchive => {
                return UndoDecision::Refused(UndoAlreadyEnded);
            }
        }
        if requested_at_ms.saturating_sub(entry.committed_at_ms) > UNDO_WINDOW_MS
            || now_ms.saturating_sub(entry.committed_at_ms) > UNDO_WINDOW_MS + UNDO_GRACE_MS
        {
            return UndoDecision::Refused(UndoWindowClosed);
        }
        let serial = entry.serial;
        let now = std::time::Instant::now();
        let from = match (entry.phase, entry.new_id.clone()) {
            (LedgerPhase::Pending, _) if !entry.move_sent => {
                self.overlay.archive_failed(native);
                entries.remove(native);
                self.publish(&entries);
                return UndoDecision::Cancelled;
            }
            (LedgerPhase::Pending, _) => {
                self.overlay.move_back_in_flight(native, now);
                let (waiting, end) = oneshot::channel();
                slot.waiting = Some(waiting);
                UndoFrom::InFlight(end)
            }
            (_, Some(new_id)) => {
                self.overlay.move_back(native, now);
                UndoFrom::Archived(new_id)
            }
            (_, None) => {
                // Hidden already, and it finished when the archive did.
                slot.entry.phase = LedgerPhase::LeftInArchive;
                self.publish(&entries);
                return UndoDecision::LeftInArchive;
            }
        };
        slot.entry.phase = LedgerPhase::MovingBack;
        // Not to be forgotten while the undo runs.
        slot.entry.finished_at = None;
        self.publish(&entries);
        UndoDecision::Accepted(serial, from)
    }

    /// The entry for a native id.
    pub fn entry(&self, native_id: &str) -> Option<LedgerEntry> {
        self.lock().get(native_id).map(|s| s.entry.clone())
    }

    /// `Pending` -> `Archived` under `new_id` (empty if unknown), here and in the
    /// overlay. False if there is no pending entry.
    pub fn archived(&self, native_id: &str, new_id: &str) -> bool {
        let Some(entry) = self
            .entry(native_id)
            .filter(|e| e.phase == LedgerPhase::Pending)
        else {
            return false;
        };
        let (end, _) = Settlement::Moved(new_id.to_owned()).into_end();
        self.archive_ended(native_id, entry.serial, end);
        true
    }

    /// Record that the move is about to be sent, or sent again. False, so
    /// nothing may be sent, if the entry was cancelled or is being undone, or
    /// its deadline has passed.
    fn mark_sent(&self, native_id: &str, serial: u64) -> bool {
        let mut entries = self.lock();
        let Some(slot) = entries.get_mut(native_id).filter(|s| {
            s.entry.serial == serial
                && s.entry.phase == LedgerPhase::Pending
                && Instant::now() < s.entry.deadline
        }) else {
            return false;
        };
        slot.entry.move_sent = true;
        true
    }

    /// Record that a move back is about to be sent. False, so nothing may be
    /// sent, if the entry is no longer being undone.
    fn mark_sent_back(&self, native_id: &str, serial: u64) -> bool {
        let mut entries = self.lock();
        let Some(slot) = entries
            .get_mut(native_id)
            .filter(|s| s.entry.serial == serial && s.entry.phase == LedgerPhase::MovingBack)
        else {
            return false;
        };
        slot.entry.move_back_sent = true;
        true
    }

    /// Settle the entry, here and in the overlay, once its archive move has
    /// ended. A move that failed, or that may have, drops the entry, so the row
    /// and count return.
    fn archive_ended(&self, native_id: &str, serial: u64, end: ArchiveEnd) -> Settled {
        let mut entries = self.lock();
        let Some(slot) = entries
            .get_mut(native_id)
            .filter(|s| s.entry.serial == serial)
        else {
            return Settled::Cancelled;
        };
        let waiting = slot.waiting.take();
        let entry = &mut slot.entry;
        let now = std::time::Instant::now();
        match &end {
            ArchiveEnd::Moved(new_id) => {
                entry.new_id = Some(new_id.clone());
                if waiting.is_some() {
                    self.overlay.archive_landed(native_id, new_id);
                } else {
                    entry.finish(LedgerPhase::Archived);
                    self.overlay.archived(native_id, new_id, now);
                }
            }
            ArchiveEnd::Gone => {
                entry.finish(LedgerPhase::Gone);
                self.overlay.gone(native_id, now);
            }
            ArchiveEnd::IdUnknown if waiting.is_some() => {
                entry.finish(LedgerPhase::LeftInArchive);
                self.overlay.move_back_failed(native_id, now);
            }
            ArchiveEnd::IdUnknown => {
                entry.finish(LedgerPhase::Archived);
                // The overlay only hides this id, and no row has an empty one.
                self.overlay.archived(native_id, "", now);
            }
            ArchiveEnd::NotMoved | ArchiveEnd::Unconfirmed => {
                self.overlay.archive_failed(native_id);
                entries.remove(native_id);
            }
        }
        self.publish(&entries);
        match waiting {
            Some(waiting) => Settled::Undo(waiting, end),
            None => Settled::Done,
        }
    }

    /// Settle the entry of an archive whose job died, if the job had not:
    /// what to audit, and any undo to tell.
    fn archive_died(&self, native_id: &str, serial: u64) -> Option<(ArchiveOutcome, Settled)> {
        let sent = {
            let entries = self.lock();
            let slot = entries.get(native_id)?;
            let open = slot.entry.phase == LedgerPhase::Pending || slot.waiting.is_some();
            if slot.entry.serial != serial || !open {
                return None;
            }
            slot.entry.move_sent
        };
        let (end, outcome) = if sent {
            (ArchiveEnd::Unconfirmed, ArchiveOutcome::Unconfirmed)
        } else {
            (ArchiveEnd::NotMoved, ArchiveOutcome::JobFailed)
        };
        match self.archive_ended(native_id, serial, end) {
            Settled::Cancelled => None,
            settled => Some((outcome, settled)),
        }
    }

    /// Settle the entry of an undo whose job died, if the job had not: what to
    /// audit.
    fn undo_died(&self, native_id: &str, serial: u64) -> Option<ArchiveOutcome> {
        let entry = self.entry(native_id)?;
        let (end, outcome) = match entry.new_id {
            Some(id) if !entry.move_back_sent => {
                (Undone::LeftInArchive(Some(id)), ArchiveOutcome::JobFailed)
            }
            _ => (Undone::Unconfirmed, ArchiveOutcome::Unconfirmed),
        };
        self.undo_ended(native_id, serial, &end).then_some(outcome)
    }

    /// Settle the entry, here and in the overlay, once its undo has ended.
    /// False if it was settled already, as it is when the archive the undo
    /// waited for left nothing to move back.
    fn undo_ended(&self, native_id: &str, serial: u64, end: &Undone) -> bool {
        let mut entries = self.lock();
        let Some(slot) = entries
            .get_mut(native_id)
            .filter(|s| s.entry.serial == serial && s.entry.phase == LedgerPhase::MovingBack)
        else {
            return false;
        };
        let entry = &mut slot.entry;
        let now = std::time::Instant::now();
        match end {
            Undone::Restored(inbox_id) => {
                entry.finish(LedgerPhase::Restored);
                entry.restored_id = Some(inbox_id.clone());
                self.overlay.restored(native_id, inbox_id, now);
            }
            Undone::Gone => {
                entry.finish(LedgerPhase::Gone);
                self.overlay.gone(native_id, now);
            }
            Undone::LeftInArchive(_) => {
                entry.finish(LedgerPhase::LeftInArchive);
                self.overlay.move_back_failed(native_id, now);
            }
            // A row for a message in the Inbox, or that may be.
            Undone::NeverLeft | Undone::Unconfirmed => {
                self.overlay.unconfirmed(native_id, now);
                entries.remove(native_id);
            }
        }
        self.publish(&entries);
        true
    }

    /// The entries, without the finished ones that are old enough to drop.
    fn lock(&self) -> MutexGuard<'_, Entries> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // Only finished entries have a finishing time.
        let before = entries.len();
        entries.retain(|_, s| {
            s.entry
                .finished_at
                .is_none_or(|at| at.elapsed() < self.timing.forget_after)
        });
        if entries.len() != before {
            self.publish(&entries);
        }
        entries
    }

    fn publish(&self, entries: &Entries) {
        let mut rows: Vec<FredArchiveRow> = entries
            .iter()
            .filter_map(|(native, s)| {
                let state = match s.entry.phase {
                    LedgerPhase::Pending => FredArchiveState::Pending,
                    LedgerPhase::Archived | LedgerPhase::LeftInArchive => {
                        FredArchiveState::Archived
                    }
                    LedgerPhase::MovingBack => FredArchiveState::MovingBack,
                    // The wire has no word for these: the replies say so.
                    LedgerPhase::Restored | LedgerPhase::Gone => return None,
                };
                Some(FredArchiveRow {
                    message_id: self.ids.shown(native)?,
                    state,
                })
            })
            .collect();
        rows.sort_by(|a, b| a.message_id.cmp(&b.message_id));
        self.rows.send_if_modified(|current| {
            let changed = *current != rows;
            if changed {
                *current = rows;
            }
            changed
        });
    }
}

// ── The service ──────────────────────────────────────────────────────────────

/// Where write tokens come from: Nostromo's own write grant.
#[async_trait::async_trait]
pub trait WriteTokens: Send + Sync {
    /// Whether there is a grant. A local check: never touches the network.
    fn has_grant(&self) -> bool;
    /// A token for moving mail; may refresh the grant over the network.
    async fn write_token(&self) -> Result<IssuedToken, WriteTokenError>;
    /// Graph refused a move for lack of permission (403), made with a token
    /// that grant `generation` issued. Ignored once that grant is replaced.
    fn permission_lost(&self, generation: u64);
    /// Graph rejected a token (401) that grant `generation` issued: the next
    /// [`write_token`](Self::write_token) has to be another one. Ignored once
    /// that grant is replaced.
    fn token_rejected(&self, generation: u64);
    /// Called by the job itself as it is about to ask for a token, so a test
    /// can make it panic with nothing sent.
    #[cfg(test)]
    fn about_to_ask(&self) {}
}

#[async_trait::async_trait]
impl WriteTokens for FredWriteConsent {
    fn has_grant(&self) -> bool {
        self.subscribe().borrow().status == FredArchiveConsentStatus::Granted
    }

    async fn write_token(&self) -> Result<IssuedToken, WriteTokenError> {
        FredWriteConsent::write_token(self).await
    }

    fn permission_lost(&self, generation: u64) {
        FredWriteConsent::permission_lost(self, generation);
    }

    fn token_rejected(&self, generation: u64) {
        FredWriteConsent::token_rejected(self, generation);
    }
}

/// The process-wide write-consent service, looked up on each use because it is
/// installed some time after startup. Until then there is no grant.
pub struct InstalledWriteConsent;

#[async_trait::async_trait]
impl WriteTokens for InstalledWriteConsent {
    fn has_grant(&self) -> bool {
        fred_write_consent_service().is_some_and(|s| s.has_grant())
    }

    async fn write_token(&self) -> Result<IssuedToken, WriteTokenError> {
        match fred_write_consent_service() {
            Some(service) => service.write_token().await,
            None => Err(WriteTokenError::NotGranted),
        }
    }

    fn permission_lost(&self, generation: u64) {
        if let Some(service) = fred_write_consent_service() {
            service.permission_lost(generation);
        }
    }

    fn token_rejected(&self, generation: u64) {
        if let Some(service) = fred_write_consent_service() {
            service.token_rejected(generation);
        }
    }
}

/// What the service is built from.
pub struct ArchiveDeps {
    /// For the account mode and the Graph client.
    pub config: Config,
    /// For tests; otherwise the shared client is fetched on first use.
    pub client: Option<GraphClient>,
    pub tokens: Arc<dyn WriteTokens>,
    pub overlay: ArchiveOverlay,
    pub statusline: StatuslineRefresher,
    pub activity_log: PathBuf,
    pub timing: ArchiveTiming,
}

/// The installed service. Clones share it.
#[derive(Clone)]
pub struct ArchiveHandle {
    inner: Arc<Inner>,
}

impl ArchiveHandle {
    /// The value of `FredState.archive`, updated on every change.
    pub fn subscribe(&self) -> watch::Receiver<Vec<FredArchiveRow>> {
        self.inner.ledger.subscribe()
    }
}

/// Build the service and register it as this daemon's archive service.
pub fn install(deps: ArchiveDeps) -> ArchiveHandle {
    let handle = build(deps);
    install_fred_archive_service(Some(Arc::new(handle.clone())));
    handle
}

fn build(deps: ArchiveDeps) -> ArchiveHandle {
    let accounts = deps.config.resolve_fred_accounts().0;
    ArchiveHandle {
        inner: Arc::new(Inner {
            ledger: ArchiveLedger::with_timing(&accounts, deps.overlay.clone(), deps.timing),
            client: OnceCell::new_with(deps.client),
            permits: Semaphore::new(deps.timing.max_moves),
            config: deps.config,
            tokens: deps.tokens,
            statusline: deps.statusline,
            activity_log: deps.activity_log,
            timing: deps.timing,
        }),
    }
}

struct Inner {
    ledger: ArchiveLedger,
    config: Config,
    client: OnceCell<GraphClient>,
    tokens: Arc<dyn WriteTokens>,
    statusline: StatuslineRefresher,
    activity_log: PathBuf,
    timing: ArchiveTiming,
    permits: Semaphore,
}

/// Why an accepted move did not happen, or could not be read back.
#[derive(Debug, Clone, Copy)]
enum Failure {
    /// The deadline passed with nothing sent.
    TimedOut,
    /// No Graph client could be had.
    NoClient,
    Token(WriteTokenError),
    Move(MoveError),
    /// The move may have been made, and nothing could tell.
    Unconfirmed,
}

impl Failure {
    /// What the client is told and what the audit records: the one mapping.
    fn classify(self) -> (FredArchiveReason, ArchiveOutcome) {
        use ArchiveOutcome as Audit;
        use FredArchiveReason as Reason;

        match self {
            Self::TimedOut | Self::NoClient => (Reason::Network, Audit::Network),
            Self::Token(WriteTokenError::NotGranted) => {
                (Reason::NeedsPermission, Audit::Permission)
            }
            Self::Token(WriteTokenError::SignInExpired) => {
                (Reason::SignInExpired, Audit::TokenExpired)
            }
            Self::Token(WriteTokenError::Unavailable) => (Reason::Network, Audit::Network),
            Self::Unconfirmed => (Reason::Unconfirmed, Audit::Unconfirmed),
            Self::Move(error) => match error {
                MoveError::Forbidden => (Reason::NeedsPermission, Audit::Permission),
                MoveError::Gone => (Reason::AlreadyGone, Audit::Gone),
                MoveError::DestinationMissing => (Reason::ServerError, Audit::NoArchiveFolder),
                MoveError::Throttled { .. } => (Reason::Throttled, Audit::Throttled),
                MoveError::TokenRejected => (Reason::SignInExpired, Audit::TokenExpired),
                MoveError::Unreachable { .. } => (Reason::Network, Audit::Network),
                MoveError::InvalidId => (Reason::InvalidRequest, Audit::MalformedId),
                MoveError::Server { .. }
                | MoveError::Rejected { .. }
                | MoveError::UnreadableReply => (Reason::ServerError, Audit::Server),
            },
        }
    }
}

/// What a failed move back leaves to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterFailure {
    /// The message was not moved: send it again.
    Resend,
    /// It may have been moved: find out before sending it again.
    Check,
    /// The message no longer exists.
    Gone,
    /// No retry can succeed.
    Refused,
}

impl Failure {
    /// `doubted` is whether an earlier attempt may have moved the message.
    fn after_move_back(self, doubted: bool) -> AfterFailure {
        match self {
            Self::TimedOut | Self::NoClient | Self::Token(WriteTokenError::Unavailable) => {
                AfterFailure::Resend
            }
            Self::Move(
                MoveError::Throttled { .. }
                | MoveError::Unreachable {
                    maybe_applied: false,
                },
            ) => AfterFailure::Resend,
            Self::Move(
                MoveError::Unreachable {
                    maybe_applied: true,
                }
                | MoveError::Server { .. }
                | MoveError::UnreadableReply,
            ) => AfterFailure::Check,
            // An earlier attempt may be why it is no longer under that id.
            Self::Move(MoveError::Gone) if doubted => AfterFailure::Check,
            Self::Move(MoveError::Gone) => AfterFailure::Gone,
            _ => AfterFailure::Refused,
        }
    }
}

/// Wait out the next step of `backoff`, or the `Retry-After` of `failure`.
async fn back_off(backoff: &mut ThrottleBackoff, failure: Option<Failure>) {
    let retry_after = match failure {
        Some(Failure::Move(MoveError::Throttled { retry_after })) => retry_after,
        _ => None,
    };
    // The one growing delay there is: a throttle's, whatever failed.
    let wait = MoveError::Throttled { retry_after }
        .backoff_wait(backoff)
        .unwrap_or_default();
    tokio::time::sleep(wait.max(MIN_RETRY_WAIT)).await;
}

/// The least time another attempt is worth making in.
const ATTEMPT_ALLOWANCE: Duration = Duration::from_secs(1);
/// The least wait between attempts, so `Retry-After: 0` cannot spin.
const MIN_RETRY_WAIT: Duration = Duration::from_millis(500);

/// Make `attempt`, and make it again after each throttle for as long as the
/// wait and another attempt fit before `deadline` and, once waited out, it is
/// `still_wanted`. `attempt` is given the time left. Any other answer is
/// returned as it is.
async fn send_with_retry<T, F, Fut>(
    deadline: Instant,
    still_wanted: impl Fn() -> bool,
    mut attempt: F,
) -> Result<T, MoveError>
where
    F: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = Result<T, MoveError>>,
{
    // This job's own: the mailbox poll's counts different requests.
    let mut backoff = ThrottleBackoff::default();
    loop {
        let answer = attempt(deadline.saturating_duration_since(Instant::now())).await;
        let Some(wait) = answer
            .as_ref()
            .err()
            .and_then(|e| e.backoff_wait(&mut backoff))
        else {
            return answer;
        };
        let wait = wait.max(MIN_RETRY_WAIT);
        let left = deadline.saturating_duration_since(Instant::now());
        if wait.saturating_add(ATTEMPT_ALLOWANCE) > left {
            return answer;
        }
        tokio::time::sleep(wait).await;
        if !still_wanted() {
            return answer;
        }
    }
}

/// What reading a message's original id says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lookup {
    /// Still under that id: it was not moved.
    Present,
    /// Graph says no item has that id any more.
    Absent,
    /// No usable answer in time. Any other 404 is one of these: a mailbox that
    /// cannot be found says nothing about the message.
    Unknown,
}

/// How an accepted move ended.
enum Settlement {
    /// Archived under this id; empty when the move is known only by its effect.
    Moved(String),
    /// The message no longer exists.
    Gone,
    /// Not archived: still in the Inbox.
    Failed(Failure),
    /// Seen in the Inbox, but the move may still be carried out. Reported as
    /// the failure it is; a waiting undo is not told that all is well.
    StillThere(Failure),
    /// It may have been archived, and the check could not tell.
    Unconfirmed,
}

impl Settlement {
    /// What this means for the ledger, and the failure to report, if any.
    fn into_end(self) -> (ArchiveEnd, Option<Failure>) {
        match self {
            Self::Moved(id) if id.is_empty() => (ArchiveEnd::IdUnknown, None),
            Self::Moved(id) => (ArchiveEnd::Moved(id), None),
            Self::Gone => (ArchiveEnd::Gone, None),
            Self::Failed(failure) => (ArchiveEnd::NotMoved, Some(failure)),
            Self::StillThere(failure) => (ArchiveEnd::Unconfirmed, Some(failure)),
            Self::Unconfirmed => (ArchiveEnd::Unconfirmed, Some(Failure::Unconfirmed)),
        }
    }
}

/// The audit outcome of a request `accept` refused.
fn refusal_outcome(reason: FredArchiveReason) -> ArchiveOutcome {
    match reason {
        FredArchiveReason::NeedsPermission => ArchiveOutcome::Permission,
        // An id that is not the Microsoft account's is not in its Inbox.
        FredArchiveReason::NotInInbox | FredArchiveReason::NotMicrosoft => {
            ArchiveOutcome::NotInInbox
        }
        // The only other refusal: the commit is too old.
        _ => ArchiveOutcome::CommitTooOld,
    }
}

const OK: FredArchiveOutcome = FredArchiveOutcome {
    ok: true,
    reason: None,
};

fn not_ok(reason: FredArchiveReason) -> FredArchiveOutcome {
    FredArchiveOutcome {
        ok: false,
        reason: Some(reason),
    }
}

impl Inner {
    fn audit(
        &self,
        action: ArchiveAction,
        outcome: ArchiveOutcome,
        message_id: &str,
        new_message_id: Option<String>,
    ) {
        fred_archive_audit::append(
            &self.activity_log,
            &ArchiveAudit {
                action,
                outcome,
                message_id: Some(message_id.to_owned()),
                new_message_id,
                // Only the operator app's requests reach the service.
                origin: ArchiveOrigin::App,
            },
        );
    }

    /// Send the move for an accepted entry, again only after a throttle, all
    /// within `deadline`. Returns the new id.
    async fn send_move(&self, entry: &LedgerEntry, deadline: Instant) -> Result<String, Failure> {
        let ready = async {
            let permit = self
                .permits
                .acquire()
                .await
                .map_err(|_| Failure::TimedOut)?;
            let (client, issued) = self.ready().await?;
            Ok::<_, Failure>((permit, client, issued))
        };
        let (_permit, client, issued) = tokio::time::timeout_at(deadline, ready)
            .await
            .map_err(|_| Failure::TimedOut)??;
        let native = entry.original_id.as_str();
        let mark_sent = || self.ledger.mark_sent(native, entry.serial);
        // `timeout_at` lets work that is ready at once past its deadline.
        if Instant::now() >= deadline || !mark_sent() {
            return Err(Failure::TimedOut);
        }
        send_with_retry(deadline, mark_sent, |limit| {
            client.move_message(&issued.token, native, MoveDestination::Archive, limit)
        })
        .await
        .map(|moved| moved.id)
        .map_err(|error| {
            self.move_refused(error, issued.generation, client.refuses_moves_locally());
            Failure::Move(error)
        })
    }

    /// Tell the write grant what a failed move says about it. The move used a
    /// token of grant `generation`; `by_us` is whether this process refused it
    /// without asking Graph.
    fn move_refused(&self, error: MoveError, generation: u64, by_us: bool) {
        match error {
            MoveError::TokenRejected => self.tokens.token_rejected(generation),
            // Any 403 revokes the grant. One about this message alone, on a
            // move within the user's own mailbox, is not documented and could
            // not be told apart here. Wrongly revoking costs one new consent;
            // wrongly keeping a dead grant would fail every archive and never
            // ask for consent. A QA daemon's own refusal says nothing about it.
            MoveError::Forbidden if !by_us => self.tokens.permission_lost(generation),
            _ => {}
        }
    }

    /// Read `native` back by its id, giving up at `deadline`.
    async fn look_up(&self, native: &str, deadline: Instant) -> Lookup {
        let Ok(client) = self.client().await else {
            return Lookup::Unknown;
        };
        let client = client.clone();
        let url = format!("/me/messages/{}?$select=id", encode_segment(native));
        // A task of its own: giving up must not cut off a token refresh.
        let read =
            tokio::spawn(async move { client.get_json::<serde::de::IgnoredAny>(&url).await });
        match tokio::time::timeout_at(deadline, read).await {
            Ok(Ok(Ok(_))) => Lookup::Present,
            Ok(Ok(Err(e)))
                if e.downcast_ref::<GraphHttpError>()
                    .is_some_and(GraphHttpError::is_item_not_found) =>
            {
                Lookup::Absent
            }
            _ => Lookup::Unknown,
        }
    }

    /// Send the move and, where its answer leaves the outcome open, read the
    /// message back before the commit deadline.
    async fn move_and_check(&self, entry: &LedgerEntry) -> Settlement {
        let (native, deadline) = (entry.original_id.as_str(), entry.deadline);
        let move_deadline = deadline
            .checked_sub(self.timing.check_reserve)
            .unwrap_or_else(Instant::now);
        let failure = match self.send_move(entry, move_deadline).await {
            Ok(new_id) => return Settlement::Moved(new_id),
            Err(failure) => failure,
        };
        let Failure::Move(error) = failure else {
            return Settlement::Failed(failure);
        };
        let unconfirmed = || {
            warn!(failure = ?failure.classify().1, "archive move could not be checked");
            Settlement::Unconfirmed
        };
        match error {
            MoveError::Unreachable {
                maybe_applied: true,
            }
            | MoveError::UnreadableReply
            | MoveError::Server { .. } => match self.look_up(native, deadline).await {
                Lookup::Absent => Settlement::Moved(String::new()),
                Lookup::Present => Settlement::StillThere(failure),
                Lookup::Unknown => unconfirmed(),
            },
            // A 404: the message is gone, or there is no Archive folder.
            MoveError::Gone | MoveError::DestinationMissing => {
                match self.look_up(native, deadline).await {
                    Lookup::Absent => Settlement::Gone,
                    Lookup::Present => {
                        Settlement::Failed(Failure::Move(MoveError::DestinationMissing))
                    }
                    // Not taken at its word: what Graph answers for a missing
                    // Archive folder is not documented.
                    Lookup::Unknown if error == MoveError::Gone => unconfirmed(),
                    Lookup::Unknown => Settlement::Failed(failure),
                }
            }
            _ => Settlement::Failed(failure),
        }
    }

    /// Send one move of `archive_id` back to the Inbox, none of it later than
    /// `last_send`. Returns the new id. An accepted undo is not held to the
    /// commit window: the attempt is only as long as one, counted from when its
    /// turn comes.
    async fn send_move_back(
        &self,
        original_id: &str,
        serial: u64,
        archive_id: &str,
        last_send: Instant,
    ) -> Result<String, Failure> {
        let _permit = tokio::time::timeout_at(last_send, self.permits.acquire())
            .await
            .map_err(|_| Failure::TimedOut)?
            .map_err(|_| Failure::TimedOut)?;
        let deadline = last_send.min(Instant::now() + self.timing.commit_window);
        let (client, issued) = tokio::time::timeout_at(deadline, self.ready())
            .await
            .map_err(|_| Failure::TimedOut)??;
        let limit = deadline.saturating_duration_since(Instant::now());
        // `timeout_at` lets work that is ready at once past its deadline.
        if limit.is_zero() || !self.ledger.mark_sent_back(original_id, serial) {
            return Err(Failure::TimedOut);
        }
        client
            .move_message(&issued.token, archive_id, MoveDestination::Inbox, limit)
            .await
            .map(|moved| moved.id)
            .map_err(|error| {
                self.move_refused(error, issued.generation, client.refuses_moves_locally());
                Failure::Move(error)
            })
    }

    /// The ids in the Inbox that could be `original_id` moved back, or `None`
    /// if that could not be told. Only the received time goes in the URL.
    async fn find_in_inbox(&self, original_id: &str, deadline: Instant) -> Option<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Page {
            value: Vec<InboxCandidate>,
        }

        let received = self.ledger.overlay.entry(original_id)?.item.received_at?;
        let second = |at: chrono::DateTime<chrono::Utc>| {
            at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let url = format!(
            "/me/mailFolders/inbox/messages?$filter=receivedDateTime ge {} and \
             receivedDateTime lt {}&$select=id,from,subject,receivedDateTime&$top=50",
            second(received),
            second(received + chrono::Duration::seconds(1)),
        );
        let client = self.client().await.ok()?.clone();
        // A task of its own: giving up must not cut off a token refresh.
        let read = tokio::spawn(async move { client.get_json::<Page>(&url).await });
        let page = tokio::time::timeout_at(deadline, read)
            .await
            .ok()?
            .ok()?
            .ok()?;
        let listed: Vec<_> = page
            .value
            .into_iter()
            .map(InboxCandidate::into_item)
            .collect();
        Some(self.ledger.overlay.arrivals(original_id, &listed))
    }

    /// Move `archive_id` back to the Inbox, however many attempts it takes, and
    /// say where the message is by `limit`. Nothing is sent, or left open, in
    /// the last [`ArchiveTiming::check_reserve`].
    async fn keep_moving_back(
        &self,
        original_id: &str,
        serial: u64,
        archive_id: &str,
        limit: Instant,
    ) -> Undone {
        let last_send = limit
            .checked_sub(self.timing.check_reserve)
            .unwrap_or_else(Instant::now);
        // This job's own: the mailbox poll's counts different requests.
        let mut backoff = ThrottleBackoff::with_base(self.timing.retry_base);
        // Whether any attempt may have moved the message.
        let mut doubted = false;
        while Instant::now() < last_send {
            let sent = self.send_move_back(original_id, serial, archive_id, last_send);
            let failure = match sent.await {
                Ok(inbox_id) => return Undone::Restored(inbox_id),
                Err(failure) => failure,
            };
            self.note_failure(failure);
            match failure.after_move_back(doubted) {
                AfterFailure::Gone => return Undone::Gone,
                AfterFailure::Refused => break,
                AfterFailure::Resend => {
                    let wait = back_off(&mut backoff, Some(failure));
                    let _ = tokio::time::timeout_at(last_send, wait).await;
                }
                AfterFailure::Check => {
                    doubted = true;
                    let found = self.find_moved_back(
                        original_id,
                        archive_id,
                        &mut backoff,
                        last_send..limit,
                    );
                    if let Some(undone) = found.await {
                        return undone;
                    }
                }
            }
        }
        // Nothing is in doubt: it is where the archive put it.
        Undone::LeftInArchive(Some(archive_id.to_owned()))
    }

    /// After a move back that may have happened, look for the message until it
    /// is found or `reserve` ends. `None` if it has not left the Archive folder.
    /// Not finding it in either place proves nothing: the Inbox listing can lag.
    async fn find_moved_back(
        &self,
        original_id: &str,
        archive_id: &str,
        backoff: &mut ThrottleBackoff,
        reserve: std::ops::Range<Instant>,
    ) -> Option<Undone> {
        // A move cut off while open may still be carried out, so seeing the
        // message in the Archive folder does not settle it.
        let cut_off = Instant::now() >= reserve.start;
        loop {
            // No waiting past the start of the reserve: that time is for this.
            let _ = tokio::time::timeout_at(reserve.start, back_off(backoff, None)).await;
            let now = Instant::now();
            let deadline = reserve.end.min(now + self.timing.commit_window);
            match self.look_up(archive_id, deadline).await {
                Lookup::Present if !cut_off => return None,
                Lookup::Absent => {
                    let found = self.find_in_inbox(original_id, deadline).await;
                    if let Some([inbox_id]) = found.as_deref() {
                        return Some(Undone::Restored(inbox_id.clone()));
                    }
                }
                Lookup::Present | Lookup::Unknown => {}
            }
            let now = Instant::now();
            if now >= reserve.start {
                tokio::time::sleep_until(reserve.end.min(now + MIN_RETRY_WAIT)).await;
            }
            if Instant::now() >= reserve.end {
                return Some(Undone::Unconfirmed);
            }
        }
    }

    /// What a move needs: the client and a write token.
    async fn ready(&self) -> Result<(&GraphClient, IssuedToken), Failure> {
        let client = self.client().await?;
        #[cfg(test)]
        self.tokens.about_to_ask();
        // A task of its own: giving up at the deadline must not cut off a
        // refresh before the new grant is saved.
        let tokens = self.tokens.clone();
        let issued = tokio::spawn(async move { tokens.write_token().await })
            .await
            .map_err(|_| Failure::Token(WriteTokenError::Unavailable))?
            .map_err(Failure::Token)?;
        Ok((client, issued))
    }

    async fn client(&self) -> Result<&GraphClient, Failure> {
        self.client
            .get_or_try_init(|| async {
                shared_graph_client(&self.config).await.map_err(|e| {
                    let class = match e {
                        UnavailableGraph::NotConfigured => "not_configured",
                        UnavailableGraph::Failed(_) => "build_failed",
                    };
                    warn!(class, "archive: no graph client");
                    Failure::NoClient
                })
            })
            .await
    }

    /// Log a failed move, and say how to answer and audit it.
    fn note_failure(&self, failure: Failure) -> (FredArchiveReason, ArchiveOutcome) {
        let (reason, outcome) = failure.classify();
        // Never the error's text: it can carry a URL or response body.
        warn!(?outcome, "archive move failed");
        (reason, outcome)
    }

    /// Carry out an accepted move and settle its entry.
    async fn run_move(self: Arc<Self>, shown: String, entry: LedgerEntry) -> FredArchiveOutcome {
        let (end, failure) = self.move_and_check(&entry).await.into_end();
        let new_id = match &end {
            ArchiveEnd::Moved(id) => self.ledger.shown_id(id),
            _ => None,
        };
        let moved = matches!(end, ArchiveEnd::Moved(_) | ArchiveEnd::IdUnknown);
        let unsent = matches!(
            failure,
            Some(Failure::TimedOut | Failure::NoClient | Failure::Token(_))
        );
        let settled = self
            .ledger
            .archive_ended(&entry.original_id, entry.serial, end);
        // Undone before anything was sent: no archive took place.
        if unsent && matches!(settled, Settled::Cancelled) {
            return OK;
        }
        let (reply, outcome) = match failure {
            Some(failure) => {
                let (reason, outcome) = self.note_failure(failure);
                (not_ok(reason), outcome)
            }
            None if moved => (OK, ArchiveOutcome::Ok),
            None => (not_ok(FredArchiveReason::AlreadyGone), ArchiveOutcome::Gone),
        };
        self.audit(ArchiveAction::Archive, outcome, &shown, new_id);
        self.expire_later();
        if moved {
            self.statusline.request();
        }
        match settled {
            // Told last, so the archive's audit entry precedes the undo's. The
            // undo reports what became of the message, not the archive.
            Settled::Undo(waiting, end) => {
                let _ = waiting.send(end);
                OK
            }
            _ => reply,
        }
    }

    /// Carry out an accepted undo, writing its one audit entry.
    async fn run_undo(
        self: Arc<Self>,
        shown: String,
        native: String,
        serial: u64,
        from: UndoFrom,
    ) -> FredArchiveOutcome {
        // From when the undo was accepted: waiting for the archive counts.
        let limit = Instant::now() + self.timing.undo_limit;
        let archived = match from {
            UndoFrom::Archived(id) => Ok(id),
            UndoFrom::InFlight(end) => match end.await {
                Ok(ArchiveEnd::Moved(id)) => Ok(id),
                Ok(ArchiveEnd::NotMoved) => Err(Undone::NeverLeft),
                Ok(ArchiveEnd::Gone) => Err(Undone::Gone),
                Ok(ArchiveEnd::IdUnknown) => Err(Undone::LeftInArchive(None)),
                // An error means the archive's job is gone without a word.
                Ok(ArchiveEnd::Unconfirmed) | Err(_) => Err(Undone::Unconfirmed),
            },
        };
        let undone = match archived {
            Ok(id) => self.keep_moving_back(&native, serial, &id, limit).await,
            Err(undone) => undone,
        };
        self.ledger.undo_ended(&native, serial, &undone);
        let (outcome, new_id, reply) = match &undone {
            Undone::Restored(id) => (ArchiveOutcome::Ok, Some(id), OK),
            Undone::NeverLeft => (ArchiveOutcome::Ok, None, OK),
            Undone::Gone => (
                ArchiveOutcome::UndoGone,
                None,
                not_ok(FredArchiveReason::AlreadyGone),
            ),
            Undone::LeftInArchive(id) => (
                ArchiveOutcome::UndoGaveUp,
                id.as_ref(),
                not_ok(FredArchiveReason::InArchiveFolder),
            ),
            Undone::Unconfirmed => (
                ArchiveOutcome::Unconfirmed,
                None,
                not_ok(FredArchiveReason::Unconfirmed),
            ),
        };
        let new_id = new_id.and_then(|id| self.ledger.shown_id(id));
        self.audit(ArchiveAction::Undo, outcome, &shown, new_id);
        self.expire_later();
        if matches!(undone, Undone::Restored(_)) {
            self.statusline.request();
        }
        reply
    }

    /// Publish again once the entry just finished is old enough to drop.
    fn expire_later(self: &Arc<Self>) {
        let inner = Arc::downgrade(self);
        let after = self.timing.forget_after;
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            if let Some(inner) = inner.upgrade() {
                // Any access prunes.
                drop(inner.ledger.lock());
            }
        });
    }

    /// Run `job` in a task of its own, so a client going away cannot cancel it,
    /// and settle its entry should it die.
    async fn detached(
        self: &Arc<Self>,
        which: Job,
        job: impl std::future::Future<Output = FredArchiveOutcome> + Send + 'static,
    ) -> FredArchiveOutcome {
        let inner = self.clone();
        let watched = tokio::spawn(async move {
            match tokio::spawn(job).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    inner.job_died(&which);
                    not_ok(FredArchiveReason::Unknown)
                }
            }
        });
        watched
            .await
            .unwrap_or_else(|_| not_ok(FredArchiveReason::Unknown))
    }

    /// Settle what a dead job left open, and write the audit entry it did not:
    /// a job audits right after settling, so an entry already settled has one.
    fn job_died(self: &Arc<Self>, job: &Job) {
        error!(action = ?job.action, "archive job died");
        let (outcome, settled) = match job.action {
            ArchiveAction::Undo => match self.ledger.undo_died(&job.native, job.serial) {
                Some(outcome) => (outcome, Settled::Done),
                None => return,
            },
            _ => match self.ledger.archive_died(&job.native, job.serial) {
                Some(died) => died,
                None => return,
            },
        };
        self.audit(job.action, outcome, &job.shown, None);
        self.expire_later();
        if let Settled::Undo(waiting, end) = settled {
            let _ = waiting.send(end);
        }
    }
}

/// What it takes to settle a job's entry without the job.
struct Job {
    /// `Archive` or `Undo`.
    action: ArchiveAction,
    shown: String,
    native: String,
    serial: u64,
}

#[async_trait::async_trait]
impl FredArchiveService for ArchiveHandle {
    async fn archive(&self, message_id: &str, committed_at_ms: i64) -> FredArchiveOutcome {
        let inner = &self.inner;
        let accepted = inner.ledger.begin_archive(
            message_id,
            committed_at_ms,
            chrono::Utc::now().timestamp_millis(),
            inner.tokens.has_grant(),
        );
        match accepted {
            Ok(entry) => {
                let job = Job {
                    action: ArchiveAction::Archive,
                    shown: message_id.to_owned(),
                    native: entry.original_id.clone(),
                    serial: entry.serial,
                };
                let run = inner.clone().run_move(message_id.to_owned(), entry);
                inner.detached(job, run).await
            }
            Err(ArchiveDecision::Refused(reason)) => {
                inner.audit(
                    ArchiveAction::Refused,
                    refusal_outcome(reason),
                    message_id,
                    None,
                );
                not_ok(reason)
            }
            // A duplicate.
            Err(_) => OK,
        }
    }

    async fn undo(&self, message_id: &str, requested_at_ms: i64) -> FredArchiveOutcome {
        let inner = &self.inner;
        let decision = inner.ledger.begin_undo(
            message_id,
            requested_at_ms,
            chrono::Utc::now().timestamp_millis(),
        );
        match decision {
            UndoDecision::Refused(outcome) => {
                inner.audit(ArchiveAction::Refused, outcome, message_id, None);
                not_ok(FredArchiveReason::UndoNotAllowed)
            }
            UndoDecision::InProgress => OK,
            UndoDecision::Cancelled => {
                inner.audit(ArchiveAction::Undo, ArchiveOutcome::Ok, message_id, None);
                OK
            }
            UndoDecision::LeftInArchive => {
                inner.audit(
                    ArchiveAction::Undo,
                    ArchiveOutcome::UndoGaveUp,
                    message_id,
                    None,
                );
                not_ok(FredArchiveReason::InArchiveFolder)
            }
            UndoDecision::Accepted(serial, from) => {
                let Some(native) = inner.ledger.native_id(message_id) else {
                    return not_ok(FredArchiveReason::NotMicrosoft);
                };
                let job = Job {
                    action: ArchiveAction::Undo,
                    shown: message_id.to_owned(),
                    native: native.to_owned(),
                    serial,
                };
                let run =
                    inner
                        .clone()
                        .run_undo(message_id.to_owned(), native.to_owned(), serial, from);
                inner.detached(job, run).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FredAccount;
    use crate::data::fred_archive_overlay::EntryState;
    use crate::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
    use crate::data::work::model::SourceState;

    use ArchiveDecision::{Accepted, Duplicate, Refused};
    use FredArchiveReason::{InvalidRequest, NeedsPermission, NotInInbox, NotMicrosoft};

    const NOW_MS: i64 = 1_800_000_000_000;

    fn account(label: &str, provider: FredProvider) -> FredAccount {
        FredAccount {
            label: label.into(),
            provider,
            email: None,
            token_cache: "unused".into(),
        }
    }

    fn configured() -> FredAccounts {
        FredAccounts::Configured(vec![
            account("home", FredProvider::Google),
            account("work", FredProvider::Microsoft),
        ])
    }

    fn item(id: &str) -> MailboxItem {
        MailboxItem {
            id: id.into(),
            is_read: false,
            ..Default::default()
        }
    }

    /// An Inbox of two unread messages, `a` and `b`.
    fn inbox() -> MailboxSnapshot {
        let when = chrono::Utc::now();
        MailboxSnapshot {
            generated_at: Some(when),
            updated_at: Some(when),
            unread_count: 2,
            items: vec![item("a"), item("b")],
            state: SourceState::Fresh,
            ..Default::default()
        }
    }

    /// A ledger over an overlay that has read [`inbox`] a minute ago.
    fn ledger_for(accounts: &FredAccounts) -> (ArchiveLedger, ArchiveOverlay) {
        let overlay = ArchiveOverlay::new();
        let read_at = std::time::Instant::now() - Duration::from_secs(60);
        overlay.apply(&inbox(), read_at);
        (ArchiveLedger::new(accounts, overlay.clone()), overlay)
    }

    fn ledger() -> (ArchiveLedger, ArchiveOverlay) {
        ledger_for(&FredAccounts::Legacy)
    }

    /// A request committed `age_ms` ago, with the write grant.
    fn accept_aged(ledger: &ArchiveLedger, id: &str, age_ms: i64) -> ArchiveDecision {
        ledger.accept(id, NOW_MS - age_ms, NOW_MS, true)
    }

    fn accept(ledger: &ArchiveLedger, id: &str) -> ArchiveDecision {
        accept_aged(ledger, id, 0)
    }

    /// The row ids and unread count shown for [`inbox`].
    fn shown(overlay: &ArchiveOverlay) -> (Vec<String>, usize) {
        let snap = overlay.apply(&inbox(), std::time::Instant::now());
        let ids = snap.items.into_iter().map(|i| i.id).collect();
        (ids, snap.unread_count)
    }

    fn assert_untouched(ledger: &ArchiveLedger, overlay: &ArchiveOverlay) {
        assert_eq!(ledger.entry("a"), None);
        assert!(overlay.entry("a").is_none());
        assert_eq!(shown(overlay), (vec!["a".into(), "b".into()], 2));
    }

    // ── Which ids are Microsoft's ───────────────────────────────────────────

    #[test]
    fn with_a_single_legacy_account_shown_ids_are_native_ids() {
        let (l, _) = ledger();
        assert_eq!(l.native_id("a"), Some("a"));
        assert_eq!(l.shown_id("a").as_deref(), Some("a"));
        assert_eq!(accept(&l, "a"), Accepted);
    }

    #[test]
    fn with_configured_accounts_the_microsoft_label_is_stripped_and_restored() {
        let (l, o) = ledger_for(&configured());
        assert_eq!(l.native_id("work:a"), Some("a"));
        assert_eq!(l.shown_id("a").as_deref(), Some("work:a"));
        assert_eq!(accept(&l, "work:a"), Accepted);
        assert_eq!(l.entry("a").unwrap().original_id, "a");
        assert_eq!(shown(&o), (vec!["b".into()], 1));
    }

    #[test]
    fn ids_that_are_not_the_microsoft_accounts_are_refused() {
        let (l, o) = ledger_for(&configured());
        // A Google id, an unknown label, and no label at all.
        for id in ["home:a", "other:a", "a"] {
            assert_eq!(l.native_id(id), None, "{id}");
            assert_eq!(accept(&l, id), Refused(NotMicrosoft), "{id}");
        }
        assert_untouched(&l, &o);
    }

    #[test]
    fn with_no_microsoft_account_nothing_can_be_archived() {
        let google_only = FredAccounts::Configured(vec![account("home", FredProvider::Google)]);
        let (l, o) = ledger_for(&google_only);
        for id in ["a", "home:a", "work:a"] {
            assert_eq!(accept(&l, id), Refused(NotMicrosoft), "{id}");
        }
        assert_eq!(l.shown_id("a"), None);
        assert_untouched(&l, &o);
    }

    // ── Refusals ────────────────────────────────────────────────────────────

    #[test]
    fn without_the_write_grant_the_request_needs_permission() {
        let (l, o) = ledger();
        assert_eq!(
            l.accept("a", NOW_MS, NOW_MS, false),
            Refused(NeedsPermission)
        );
        // The missing grant is reported ahead of an old commit time.
        assert_eq!(
            l.accept("a", NOW_MS - 60_000, NOW_MS, false),
            Refused(NeedsPermission)
        );
        assert_untouched(&l, &o);
    }

    #[test]
    fn a_commit_more_than_ten_seconds_old_is_refused() {
        let (l, o) = ledger();
        assert_eq!(accept_aged(&l, "a", 10_001), Refused(InvalidRequest));
        assert_untouched(&l, &o);
    }

    #[test]
    fn a_message_not_in_the_latest_raw_inbox_is_refused() {
        let (l, o) = ledger();
        assert_eq!(accept(&l, "zzz"), Refused(NotInInbox));
        assert_eq!(l.entry("zzz"), None);
        assert!(o.entry("zzz").is_none());

        let mut without_a = inbox();
        without_a.items.remove(0);
        o.apply(&without_a, std::time::Instant::now());
        assert_eq!(accept(&l, "a"), Refused(NotInInbox));
        assert_eq!(l.entry("a"), None);
        assert!(o.entry("a").is_none());
    }

    #[test]
    fn a_message_the_overlay_will_not_begin_is_not_in_the_inbox() {
        let (l, o) = ledger();
        assert!(o.begin(item("a"), std::time::Instant::now()));
        assert_eq!(accept(&l, "a"), Refused(NotInInbox));
        assert_eq!(l.entry("a"), None);
    }

    // ── Accepting ───────────────────────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn accepting_records_a_pending_move_and_removes_the_row_and_unread_at_once() {
        let (l, o) = ledger();
        assert_eq!(accept_aged(&l, "a", 4_000), Accepted);

        let e = l.entry("a").unwrap();
        assert_eq!(e.original_id, "a");
        assert_eq!(e.phase, LedgerPhase::Pending);
        assert_eq!(e.new_id, None);
        assert!(!e.move_sent);
        assert_eq!(e.committed_at_ms, NOW_MS - 4_000);
        assert_eq!(e.deadline, Instant::now() + Duration::from_secs(6));
        assert_eq!(o.entry("a").unwrap().state, EntryState::Pending);
        assert_eq!(shown(&o), (vec!["b".into()], 1));
    }

    #[test]
    fn a_commit_exactly_ten_seconds_old_is_accepted() {
        let (l, _) = ledger();
        assert_eq!(accept_aged(&l, "a", 10_000), Accepted);
    }

    #[tokio::test(start_paused = true)]
    async fn a_commit_time_in_the_future_counts_as_now() {
        let (l, _) = ledger();
        assert_eq!(accept_aged(&l, "a", -3_600_000), Accepted);
        let e = l.entry("a").unwrap();
        assert_eq!(e.committed_at_ms, NOW_MS);
        assert_eq!(e.deadline, Instant::now() + Duration::from_secs(10));
    }

    // ── Duplicates and completion ───────────────────────────────────────────

    #[test]
    fn a_repeat_request_is_a_duplicate_while_pending_and_after_archiving() {
        let (l, o) = ledger();
        assert_eq!(accept(&l, "a"), Accepted);
        let first = l.entry("a");

        // Even once it has left the raw Inbox, with no grant and an old time.
        let mut gone = inbox();
        gone.items.remove(0);
        o.apply(&gone, std::time::Instant::now());
        let repeat = || l.accept("a", NOW_MS - 60_000, NOW_MS, false);
        assert_eq!(repeat(), Duplicate);
        assert_eq!(accept(&l, "a"), Duplicate);
        assert_eq!(l.entry("a"), first);

        assert!(l.archived("a", "arch-a"));
        assert_eq!(repeat(), Duplicate);
        assert_eq!(accept(&l, "a"), Duplicate);
    }

    #[test]
    fn archived_completes_only_a_pending_entry() {
        let (l, _) = ledger();
        assert!(!l.archived("a", "arch-a"));
        assert_eq!(l.entry("a"), None);

        assert_eq!(accept(&l, "a"), Accepted);
        assert!(l.archived("a", "arch-a"));
        assert!(!l.archived("a", "other"));
        let e = l.entry("a").unwrap();
        assert_eq!(e.phase, LedgerPhase::Archived);
        assert_eq!(e.new_id.as_deref(), Some("arch-a"));
    }

    #[test]
    fn archived_with_an_empty_id_records_no_new_id() {
        let (l, _) = ledger();
        assert_eq!(accept(&l, "a"), Accepted);
        assert!(l.archived("a", ""));
        let e = l.entry("a").unwrap();
        assert_eq!(e.phase, LedgerPhase::Archived);
        assert_eq!(e.new_id, None);
    }

    #[tokio::test(start_paused = true)]
    async fn archived_entries_are_dropped_thirty_minutes_after_they_finish() {
        let (l, _) = ledger();
        assert_eq!(accept(&l, "a"), Accepted);
        assert_eq!(accept(&l, "b"), Accepted);
        tokio::time::advance(Duration::from_secs(20 * 60)).await;
        assert!(l.archived("a", "arch-a"));

        tokio::time::advance(Duration::from_secs(30 * 60 - 1)).await;
        assert!(l.entry("a").is_some());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(l.entry("a"), None);
        // Still pending after fifty minutes.
        assert_eq!(l.entry("b").unwrap().phase, LedgerPhase::Pending);
    }

    // ── Waiting out a throttle ──────────────────────────────────────────────

    /// The retry loop alone: a paused clock and a fake attempt, no sockets.
    mod retry {
        use super::*;

        use std::collections::VecDeque;

        const SECOND: Duration = Duration::from_secs(1);

        type Answer = Result<&'static str, MoveError>;

        fn throttled(retry_after: Option<Duration>) -> Answer {
            Err(MoveError::Throttled { retry_after })
        }

        fn after(seconds: u64) -> Answer {
            throttled(Some(Duration::from_secs(seconds)))
        }

        struct Run {
            answer: Answer,
            /// (time since the start, limit given) of every attempt.
            attempts: Vec<(Duration, Duration)>,
            took: Duration,
        }

        /// Run the loop with `window` left, answering from `script` at once.
        async fn run(window: Duration, script: Vec<Answer>) -> Run {
            let mut script = VecDeque::from(script);
            let mut attempts = Vec::new();
            let began = Instant::now();
            let answer = send_with_retry(
                began + window,
                || true,
                |limit| {
                    attempts.push((began.elapsed(), limit));
                    std::future::ready(script.pop_front().expect("one attempt too many"))
                },
            )
            .await;
            Run {
                answer,
                attempts,
                took: began.elapsed(),
            }
        }

        /// The paused clock may round a sleep up by a millisecond.
        fn about(actual: Duration, expected: Duration) -> bool {
            actual >= expected && actual <= expected + Duration::from_millis(5)
        }

        #[tokio::test(start_paused = true)]
        async fn a_first_answer_that_is_not_a_throttle_is_returned_after_one_attempt() {
            let cases: [Answer; 9] = [
                Ok("new-a"),
                Err(MoveError::Server { status: 500 }),
                Err(MoveError::Server { status: 503 }),
                Err(MoveError::Unreachable {
                    maybe_applied: true,
                }),
                Err(MoveError::Unreachable {
                    maybe_applied: false,
                }),
                Err(MoveError::UnreadableReply),
                Err(MoveError::Forbidden),
                Err(MoveError::TokenRejected),
                Err(MoveError::Gone),
            ];
            for answer in cases {
                let run = run(8 * SECOND, vec![answer]).await;
                assert_eq!(run.answer, answer);
                assert_eq!(run.attempts, vec![(Duration::ZERO, 8 * SECOND)]);
                assert_eq!(run.took, Duration::ZERO, "{answer:?}");
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_throttle_is_retried_after_the_servers_retry_after_with_the_time_left() {
            let run = run(8 * SECOND, vec![after(3), Ok("new-a")]).await;

            assert_eq!(run.answer, Ok("new-a"));
            assert_eq!(run.attempts.len(), 2);
            let (at, limit) = run.attempts[1];
            assert!(about(at, 3 * SECOND), "{at:?}");
            assert_eq!(limit, 8 * SECOND - at);
        }

        #[tokio::test(start_paused = true)]
        async fn a_wait_that_leaves_a_second_for_another_attempt_is_taken() {
            let run = run(8 * SECOND, vec![after(7), Ok("new-a")]).await;

            assert_eq!(run.answer, Ok("new-a"));
            assert_eq!(run.attempts.len(), 2);
        }

        #[tokio::test(start_paused = true)]
        async fn a_wait_that_leaves_no_room_for_another_attempt_gives_up_at_once() {
            for wait in [
                Duration::from_millis(7_500),
                8 * SECOND,
                Duration::from_secs(900),
            ] {
                let run = run(8 * SECOND, vec![throttled(Some(wait))]).await;

                assert_eq!(run.answer, throttled(Some(wait)), "{wait:?}");
                assert_eq!(run.attempts.len(), 1, "{wait:?}");
                assert_eq!(run.took, Duration::ZERO, "{wait:?}: no pointless wait");
            }
        }

        #[tokio::test(start_paused = true)]
        async fn time_spent_on_earlier_attempts_counts_against_the_room_left() {
            let began = Instant::now();
            let mut attempts = 0;
            let answer: Answer = send_with_retry(
                began + 8 * SECOND,
                || true,
                |_| {
                    attempts += 1;
                    async {
                        tokio::time::sleep(6 * SECOND).await;
                        after(2)
                    }
                },
            )
            .await;

            assert_eq!(answer, after(2));
            assert_eq!(attempts, 1);
            assert!(about(began.elapsed(), 6 * SECOND));
        }

        #[tokio::test(start_paused = true)]
        async fn throttles_without_retry_after_back_off_two_then_four_seconds_until_no_room() {
            let none = throttled(None);
            let run = run(10 * SECOND, vec![none, none, none]).await;

            assert_eq!(run.answer, none);
            assert_eq!(run.attempts.len(), 3);
            let first = run.attempts[1].0;
            let second = run.attempts[2].0 - first;
            // The shared backoff: 2 s then 4 s, each with up to 25 % jitter.
            assert!(
                (2 * SECOND..=Duration::from_millis(2_505)).contains(&first),
                "{first:?}"
            );
            assert!(
                (4 * SECOND..=Duration::from_millis(5_005)).contains(&second),
                "{second:?}"
            );
            assert_eq!(run.took, run.attempts[2].0, "no wait after the last");
            assert!(run.took < 10 * SECOND);
        }

        #[tokio::test(start_paused = true)]
        async fn each_job_starts_its_own_backoff_at_the_first_step() {
            let script = || vec![throttled(None), Ok("new")];
            let (one, two) = tokio::join!(run(10 * SECOND, script()), run(10 * SECOND, script()));
            let later = run(10 * SECOND, script()).await;

            for run in [one, two, later] {
                let wait = run.attempts[1].0;
                assert!(
                    (2 * SECOND..=Duration::from_millis(2_505)).contains(&wait),
                    "{wait:?}"
                );
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_throttled_attempt_no_longer_wanted_after_the_wait_is_not_made_again() {
            let began = Instant::now();
            let mut attempts = 0;
            let answer: Answer = send_with_retry(
                began + 8 * SECOND,
                // Wanted when the throttle came, not by the end of the wait.
                || began.elapsed() < SECOND,
                |_| {
                    attempts += 1;
                    std::future::ready(after(3))
                },
            )
            .await;

            assert_eq!(answer, after(3));
            assert_eq!(attempts, 1);
        }

        #[tokio::test(start_paused = true)]
        async fn an_answer_that_is_not_a_throttle_never_asks_whether_it_is_still_wanted() {
            let cases: [Answer; 4] = [
                Ok("new-a"),
                Err(MoveError::Server { status: 500 }),
                Err(MoveError::Unreachable {
                    maybe_applied: true,
                }),
                Err(MoveError::Gone),
            ];
            for answer in cases {
                let asked = std::cell::Cell::new(0);
                let got = send_with_retry(
                    Instant::now() + 8 * SECOND,
                    || {
                        asked.set(asked.get() + 1);
                        false
                    },
                    |_| std::future::ready(answer),
                )
                .await;

                assert_eq!(got, answer);
                assert_eq!(asked.get(), 0, "{answer:?}");
            }
        }
    }

    // ── The service ─────────────────────────────────────────────────────────

    /// The service against a fake Graph, a temporary activity log and a fake
    /// statusline script. Real time throughout: paused time and sockets do not
    /// mix.
    mod service {
        use super::*;

        use std::io::Write as _;
        use std::path::Path;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use serde_json::{json, Value};
        use tempfile::TempDir;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        use crate::data::graph_client::{GraphOptions, WriteToken};
        use FredArchiveReason as Reason;

        /// Generous: only reached when the behaviour is broken.
        const PATIENCE: Duration = Duration::from_secs(20);
        /// How long to watch for something that must not happen.
        const GRACE: Duration = Duration::from_millis(500);

        const WRITE_SCOPE: &str = "Mail.ReadWrite Mail.Read Calendars.Read";

        /// A write grant whose token fetch can be slow or fail, and which can
        /// kill the job calling it.
        struct FakeTokens {
            granted: bool,
            delay: Duration,
            error: Option<WriteTokenError>,
            /// Which fetches, counted from 0, find the refresh unavailable.
            outage: std::ops::Range<usize>,
            fetched: AtomicUsize,
            /// Which grant the tokens come from.
            generation: AtomicU64,
            /// The generation given with each refusal of a move: 403, then 401.
            lost: Mutex<Vec<u64>>,
            rejected: Mutex<Vec<u64>>,
            /// Panic as this ask for a token, counted from 0, is about to be made.
            dies_asking: Option<usize>,
            asked: AtomicUsize,
            /// Panic on being told of a 403.
            dies_on_lost: bool,
        }

        impl FakeTokens {
            fn granted() -> Self {
                Self {
                    granted: true,
                    delay: Duration::ZERO,
                    error: None,
                    outage: 0..0,
                    fetched: AtomicUsize::new(0),
                    generation: AtomicU64::new(0),
                    lost: Mutex::default(),
                    rejected: Mutex::default(),
                    dies_asking: None,
                    asked: AtomicUsize::new(0),
                    dies_on_lost: false,
                }
            }

            /// Tokens of grant `generation`.
            fn of_grant(generation: u64) -> Self {
                Self {
                    generation: AtomicU64::new(generation),
                    ..Self::granted()
                }
            }

            /// (403s, 401s) as the generations they were reported with.
            fn refusals(&self) -> (Vec<u64>, Vec<u64>) {
                let of = |list: &Mutex<Vec<u64>>| list.lock().unwrap().clone();
                (of(&self.lost), of(&self.rejected))
            }
        }

        #[async_trait::async_trait]
        impl WriteTokens for FakeTokens {
            fn has_grant(&self) -> bool {
                self.granted
            }

            async fn write_token(&self) -> Result<IssuedToken, WriteTokenError> {
                tokio::time::sleep(self.delay).await;
                let fetch = self.fetched.fetch_add(1, Ordering::SeqCst);
                let outage = self.outage.contains(&fetch);
                match self
                    .error
                    .or(outage.then_some(WriteTokenError::Unavailable))
                {
                    Some(error) => Err(error),
                    None => Ok(IssuedToken {
                        token: WriteToken::from_grant("fake-write-token".into(), WRITE_SCOPE)
                            .unwrap(),
                        generation: self.generation.load(Ordering::SeqCst),
                    }),
                }
            }

            fn permission_lost(&self, generation: u64) {
                self.lost.lock().unwrap().push(generation);
                assert!(!self.dies_on_lost, "the job dies on the 403");
            }

            fn token_rejected(&self, generation: u64) {
                self.rejected.lock().unwrap().push(generation);
            }

            fn about_to_ask(&self) {
                let ask = self.asked.fetch_add(1, Ordering::SeqCst);
                assert_ne!(self.dies_asking, Some(ask), "the job dies asking");
            }
        }

        /// An Inbox of three unread messages, `a`, `b` and `c`.
        fn mail() -> MailboxSnapshot {
            MailboxSnapshot {
                unread_count: 3,
                items: vec![item("a"), item("b"), item("c")],
                ..inbox()
            }
        }

        /// Write an executable script that records each run in `dir/runs`. A
        /// child does the writing, so no write descriptor can leak (ETXTBSY).
        fn refresh_script(dir: &Path) -> PathBuf {
            let path = dir.join("fake-refresh");
            let mut writer = std::process::Command::new("/bin/sh")
                .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
                .arg(&path)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("spawn script writer");
            write!(
                writer.stdin.take().expect("writer stdin"),
                "#!/bin/sh\necho ran >> \"$(dirname \"$0\")/runs\"\n"
            )
            .expect("write script");
            assert!(writer.wait().expect("script writer").success());
            path
        }

        struct Fx {
            server: MockServer,
            dir: TempDir,
            overlay: ArchiveOverlay,
        }

        impl Fx {
            async fn new() -> Self {
                let overlay = ArchiveOverlay::new();
                let read_at = std::time::Instant::now() - Duration::from_secs(60);
                overlay.apply(&mail(), read_at);
                let dir = TempDir::new().unwrap();
                // The check after an unclear move uses the read sign-in.
                write_token_file(dir.path().join("graph-token.json"), "read-token");
                Fx {
                    server: MockServer::start().await,
                    dir,
                    overlay,
                }
            }

            fn log_path(&self) -> PathBuf {
                self.dir.path().join("activity.jsonl")
            }

            async fn client_at(&self, graph_base: String) -> GraphClient {
                GraphClient::with_options(
                    "archive-test-client".into(),
                    "contoso-tenant".into(),
                    self.dir.path().join("graph-token.json"),
                    GraphOptions {
                        use_m365_cli: false,
                        graph_base,
                        login_base: self.server.uri(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
            }

            async fn deps(&self, tokens: Arc<dyn WriteTokens>) -> ArchiveDeps {
                ArchiveDeps {
                    config: Config {
                        fred_accounts: None,
                        ..Config::default()
                    },
                    client: Some(self.client_at(self.server.uri()).await),
                    tokens,
                    overlay: self.overlay.clone(),
                    statusline: StatuslineRefresher::new(refresh_script(self.dir.path())),
                    activity_log: self.log_path(),
                    timing: ArchiveTiming::default(),
                }
            }

            async fn service(&self, tokens: &Arc<FakeTokens>) -> ArchiveHandle {
                build(self.deps(tokens.clone()).await)
            }

            async fn service_within(
                &self,
                tokens: &Arc<FakeTokens>,
                commit_window: Duration,
            ) -> ArchiveHandle {
                let mut deps = self.deps(tokens.clone()).await;
                deps.timing.commit_window = commit_window;
                // No time held back: these are about the deadline itself.
                deps.timing.check_reserve = Duration::ZERO;
                build(deps)
            }

            /// A service whose move attempts stop `reserve` before the commit
            /// window ends, leaving that long to check what happened.
            async fn service_reserving(
                &self,
                commit_window: Duration,
                reserve: Duration,
            ) -> ArchiveHandle {
                let mut deps = self.deps(Arc::new(FakeTokens::granted())).await;
                deps.timing.commit_window = commit_window;
                deps.timing.check_reserve = reserve;
                build(deps)
            }

            /// Answer the first move of `id` with `response`; later ones fall
            /// through to whatever [`on_move`](Self::on_move) mounted.
            async fn on_first_move(&self, id: &str, response: ResponseTemplate) {
                Mock::given(method("POST"))
                    .and(path(format!("/me/messages/{id}/move")))
                    .respond_with(response)
                    .up_to_n_times(1)
                    .with_priority(1)
                    .mount(&self.server)
                    .await;
            }

            /// Answer the check of whether `id` is still there.
            async fn on_check(&self, id: &str, response: ResponseTemplate) {
                Mock::given(method("GET"))
                    .and(path(format!("/me/messages/{id}")))
                    .and(query_param("$select", "id"))
                    .respond_with(response)
                    .mount(&self.server)
                    .await;
            }

            /// (moves sent, checks made).
            async fn traffic(&self) -> (usize, usize) {
                let sent = self.server.received_requests().await.unwrap();
                let moves = sent
                    .iter()
                    .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/move"))
                    .count();
                let checks = sent.iter().filter(|r| r.method.as_str() == "GET").count();
                (moves, checks)
            }

            /// Answer the move of `id` with `response`.
            async fn on_move(&self, id: &str, response: ResponseTemplate) {
                Mock::given(method("POST"))
                    .and(path(format!("/me/messages/{id}/move")))
                    .respond_with(response)
                    .mount(&self.server)
                    .await;
            }

            /// (path, authorization, body) of every request Graph has had.
            async fn requests(&self) -> Vec<(String, String, Value)> {
                self.server
                    .received_requests()
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|r| {
                        let auth = r
                            .headers
                            .get("authorization")
                            .map(|v| v.to_str().unwrap().to_owned())
                            .unwrap_or_default();
                        let body = serde_json::from_slice(&r.body).unwrap_or_default();
                        (r.url.path().to_owned(), auth, body)
                    })
                    .collect()
            }

            fn audit(&self) -> Vec<Value> {
                std::fs::read_to_string(self.log_path())
                    .unwrap_or_default()
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect()
            }

            /// (action, outcome) of every audit entry.
            fn audited(&self) -> Vec<(String, String)> {
                self.audit()
                    .iter()
                    .map(|l| {
                        (
                            l["action"].as_str().unwrap().to_owned(),
                            l["outcome"].as_str().unwrap().to_owned(),
                        )
                    })
                    .collect()
            }

            fn refresh_runs(&self) -> usize {
                std::fs::read_to_string(self.dir.path().join("runs"))
                    .unwrap_or_default()
                    .lines()
                    .count()
            }

            /// The row ids and unread count the pane would show for [`mail`].
            fn pane(&self) -> (Vec<String>, usize) {
                let snap = self.overlay.apply(&mail(), std::time::Instant::now());
                let ids = snap.items.into_iter().map(|i| i.id).collect();
                (ids, snap.unread_count)
            }

            fn assert_all_shown(&self) {
                assert_eq!(self.pane(), (vec!["a".into(), "b".into(), "c".into()], 3));
            }
        }

        fn moved_to(new_id: &str) -> ResponseTemplate {
            ResponseTemplate::new(201).set_body_json(json!({ "id": new_id }))
        }

        /// The check's answer for a message that did not move.
        fn still_there() -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_json(json!({ "id": "a" }))
        }

        /// The check's answer for a message no longer under its old id.
        fn not_found() -> ResponseTemplate {
            ResponseTemplate::new(404)
                .set_body_json(json!({ "error": { "code": "ErrorItemNotFound" } }))
        }

        fn secs(seconds: u64) -> Duration {
            Duration::from_secs(seconds)
        }

        /// `a` was archived, found out by the check: its new id is unknown.
        async fn assert_archived_unseen(fx: &Fx, handle: &ArchiveHandle) {
            assert_eq!(rows(handle), vec![row("a", FredArchiveState::Archived)]);
            let entry = handle.inner.ledger.entry("a").unwrap();
            assert_eq!(entry.phase, LedgerPhase::Archived);
            assert_eq!(entry.new_id.as_deref().unwrap_or_default(), "");
            let kept = fx.overlay.entry("a").unwrap();
            assert_eq!(kept.state, EntryState::Archived);
            assert_eq!(kept.archive_id.as_deref().unwrap_or_default(), "");
            assert!(kept.confirmed_at.is_some(), "the overlay is confirmed");
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            let line = &fx.audit()[0];
            assert_eq!(line["message_id"], "a");
            assert_eq!(line.get("new_message_id"), None);
            eventually("the statusline refresh", || fx.refresh_runs() == 1).await;
        }

        fn rows(handle: &ArchiveHandle) -> Vec<(String, FredArchiveState)> {
            handle
                .subscribe()
                .borrow()
                .iter()
                .map(|r| (r.message_id.clone(), r.state))
                .collect()
        }

        fn row(id: &str, state: FredArchiveState) -> (String, FredArchiveState) {
            (id.to_owned(), state)
        }

        fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(a, o)| ((*a).to_owned(), (*o).to_owned()))
                .collect()
        }

        fn now_ms() -> i64 {
            chrono::Utc::now().timestamp_millis()
        }

        async fn archive(handle: &ArchiveHandle, id: &str) -> FredArchiveOutcome {
            tokio::time::timeout(PATIENCE, handle.archive(id, now_ms()))
                .await
                .expect("archive never answered")
        }

        fn start(handle: &ArchiveHandle, id: &str) -> tokio::task::JoinHandle<FredArchiveOutcome> {
            let (handle, id) = (handle.clone(), id.to_owned());
            tokio::spawn(async move { archive(&handle, &id).await })
        }

        async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
            let began = std::time::Instant::now();
            while !done() {
                assert!(began.elapsed() < PATIENCE, "timed out waiting for {what}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        async fn wait_for_requests(fx: &Fx, count: usize) {
            let began = std::time::Instant::now();
            while fx.requests().await.len() < count {
                assert!(
                    began.elapsed() < PATIENCE,
                    "Graph never had {count} requests"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        #[test]
        fn production_allows_ten_seconds_and_two_moves_at_once() {
            let timing = ArchiveTiming::default();
            assert_eq!(timing.commit_window, Duration::from_secs(10));
            assert_eq!(timing.check_reserve, Duration::from_secs(2));
            assert_eq!(timing.max_moves, 2);
            assert_eq!(timing.forget_after, Duration::from_secs(30 * 60));
            assert_eq!(timing.undo_limit, Duration::from_secs(30));
            assert_eq!(timing.retry_base, Duration::from_secs(2));
        }

        // ── Success ─────────────────────────────────────────────────────────

        #[tokio::test]
        async fn an_archive_moves_the_message_once_and_records_it() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let tokens = Arc::new(FakeTokens::granted());
            let handle = fx.service(&tokens).await;

            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(
                fx.requests().await,
                vec![(
                    "/me/messages/a/move".to_owned(),
                    "Bearer fake-write-token".to_owned(),
                    json!({ "destinationId": "archive" }),
                )]
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            let line = &fx.audit()[0];
            assert_eq!(line["message_id"], "a");
            assert_eq!(line["new_message_id"], "new-a");
            let kept = fx.overlay.entry("a").unwrap();
            assert_eq!(kept.state, EntryState::Archived);
            assert_eq!(kept.archive_id.as_deref(), Some("new-a"));
            assert!(kept.confirmed_at.is_some(), "the overlay is confirmed");
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);

            eventually("the statusline refresh", || fx.refresh_runs() > 0).await;
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.refresh_runs(), 1);
        }

        #[tokio::test]
        async fn the_row_and_unread_count_go_while_graph_has_yet_to_answer() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_secs(2)))
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let mut published = handle.subscribe();

            let request = start(&handle, "a");
            wait_for_requests(&fx, 1).await;

            assert!(!request.is_finished());
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert_eq!(
                *published.borrow_and_update(),
                vec![FredArchiveRow {
                    message_id: "a".into(),
                    state: FredArchiveState::Pending,
                }]
            );
            assert!(fx.audit().is_empty(), "nothing to record yet");

            assert_eq!(request.await.unwrap(), OK);
            assert!(published.has_changed().unwrap());
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
        }

        #[tokio::test]
        async fn a_client_going_away_does_not_cancel_an_accepted_move() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_millis(800)))
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            {
                let request = handle.archive("a", now_ms());
                tokio::pin!(request);
                tokio::select! {
                    _ = &mut request => panic!("answered before Graph did"),
                    () = wait_for_requests(&fx, 1) => {}
                }
            } // dropped here

            eventually("the move to be recorded", || !fx.audit().is_empty()).await;
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
            eventually("the statusline refresh", || fx.refresh_runs() == 1).await;
        }

        #[tokio::test]
        async fn an_archived_entry_leaves_the_published_rows_when_it_expires() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.forget_after = Duration::from_millis(400);
            let handle = build(deps);
            let mut published = handle.subscribe();

            assert_eq!(archive(&handle, "a").await, OK);
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
            published.borrow_and_update();

            // Nothing else touches the service: it has to publish by itself.
            tokio::time::timeout(PATIENCE, published.changed())
                .await
                .expect("the expiry was never published")
                .unwrap();
            assert_eq!(rows(&handle), vec![]);
        }

        #[tokio::test]
        async fn a_labelled_account_is_moved_by_native_id_and_reported_by_shown_id() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.config.fred_accounts = toml::from_str::<toml::Table>(
                "[[fred_accounts]]\nlabel = \"work\"\nprovider = \"microsoft\"\n",
            )
            .unwrap()
            .remove("fred_accounts");
            let handle = build(deps);

            assert_eq!(archive(&handle, "work:a").await, OK);

            assert_eq!(fx.requests().await[0].0, "/me/messages/a/move");
            assert_eq!(
                rows(&handle),
                vec![row("work:a", FredArchiveState::Archived)]
            );
            let line = &fx.audit()[0];
            assert_eq!(line["message_id"], "work:a");
            assert_eq!(line["new_message_id"], "work:new-a");
        }

        // ── Duplicates and concurrency ──────────────────────────────────────

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn two_requests_at_once_move_the_message_once() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_millis(300)))
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            let (first, second) = (start(&handle, "a"), start(&handle, "a"));
            assert_eq!(first.await.unwrap(), OK);
            assert_eq!(second.await.unwrap(), OK);

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            assert_eq!(fx.refresh_runs(), 1);
        }

        #[tokio::test]
        async fn a_duplicate_is_ok_at_once_without_a_move_or_an_audit_entry() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_secs(3)))
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let first = start(&handle, "a");
            wait_for_requests(&fx, 1).await;

            assert_eq!(archive(&handle, "a").await, OK);
            assert!(!first.is_finished(), "a duplicate does not wait");
            assert!(fx.audit().is_empty());

            assert_eq!(first.await.unwrap(), OK);
            assert_eq!(archive(&handle, "a").await, OK);
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            assert_eq!(fx.refresh_runs(), 1);
        }

        #[tokio::test]
        async fn no_more_than_two_moves_are_in_flight_at_once() {
            let fx = Fx::new().await;
            for id in ["a", "b", "c"] {
                let slow = moved_to(&format!("new-{id}")).set_delay(Duration::from_millis(1500));
                fx.on_move(id, slow).await;
            }
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            let requests = ["a", "b", "c"].map(|id| start(&handle, id));
            wait_for_requests(&fx, 2).await;
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 2);

            for request in requests {
                assert_eq!(request.await.unwrap(), OK);
            }
            assert_eq!(fx.requests().await.len(), 3);
            assert_eq!(fx.audited(), entries(&[("archive", "ok"); 3]));
        }

        // ── Refusals ────────────────────────────────────────────────────────

        #[tokio::test]
        async fn each_refusal_is_returned_audited_once_and_sends_nothing() {
            let fx = Fx::new().await;
            let granted = Arc::new(FakeTokens::granted());
            let ungranted = Arc::new(FakeTokens {
                granted: false,
                ..FakeTokens::granted()
            });
            let handle = fx.service(&granted).await;
            let without_grant = fx.service(&ungranted).await;

            let old = handle.archive("a", now_ms() - 60_000).await;
            assert_eq!(old, not_ok(Reason::InvalidRequest));
            assert_eq!(archive(&handle, "zzz").await, not_ok(Reason::NotInInbox));
            assert_eq!(
                archive(&without_grant, "a").await,
                not_ok(Reason::NeedsPermission)
            );

            assert_eq!(
                fx.audited(),
                entries(&[
                    ("refused", "commit_too_old"),
                    ("refused", "not_in_inbox"),
                    ("refused", "permission"),
                ])
            );
            tokio::time::sleep(GRACE).await;
            assert!(fx.requests().await.is_empty());
            assert_eq!(granted.fetched.load(Ordering::SeqCst), 0);
            assert_eq!(ungranted.fetched.load(Ordering::SeqCst), 0);
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(fx.refresh_runs(), 0);
            fx.assert_all_shown();
        }

        // ── Only Nostromo's own grant moves mail ────────────────────────────

        fn write_token_file(path: PathBuf, access_token: &str) {
            let token = json!({
                "access_token": access_token,
                "refresh_token": "refresh-SECRET",
                "expires_at": chrono::Utc::now().timestamp() + 3600,
                "scope": WRITE_SCOPE,
            });
            std::fs::write(path, token.to_string()).unwrap();
        }

        /// The real consent service over a client holding a borrowed read token
        /// (with write scopes, even), and the archive service using both.
        async fn with_real_consent(fx: &Fx, grant: bool) -> ArchiveHandle {
            write_token_file(fx.dir.path().join("graph-token.json"), "borrowed-read");
            let grant_path = fx.dir.path().join("graph-write-token.json");
            if grant {
                write_token_file(grant_path.clone(), "own-grant");
            }
            let client = fx.client_at(fx.server.uri()).await;

            // The client really does hold the borrowed token.
            Mock::given(method("GET"))
                .and(path("/me"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
                .mount(&fx.server)
                .await;
            client.get_json::<Value>("/me").await.unwrap();
            assert_eq!(fx.requests().await[0].1, "Bearer borrowed-read");

            let consent = Arc::new(FredWriteConsent::with_client(client.clone(), grant_path));
            let mut deps = fx.deps(consent).await;
            deps.client = Some(client);
            build(deps)
        }

        #[tokio::test]
        async fn a_borrowed_read_token_never_moves_mail_without_a_grant() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let handle = with_real_consent(&fx, false).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::NeedsPermission));

            tokio::time::sleep(GRACE).await;
            let sent = fx.requests().await;
            assert_eq!(sent.len(), 1, "only the read: {sent:?}");
            assert_eq!(fx.audited(), entries(&[("refused", "permission")]));
            assert_eq!(rows(&handle), vec![]);
            fx.assert_all_shown();
        }

        #[tokio::test]
        async fn with_a_grant_the_move_carries_the_grants_token_not_the_read_one() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let handle = with_real_consent(&fx, true).await;

            assert_eq!(archive(&handle, "a").await, OK);

            let sent = fx.requests().await;
            assert_eq!(sent[1].0, "/me/messages/a/move");
            assert_eq!(sent[1].1, "Bearer own-grant");
        }

        // ── Failures ────────────────────────────────────────────────────────

        /// The row and count are back, nothing is published or kept, and there
        /// is the one audit entry.
        fn assert_failed(fx: &Fx, handle: &ArchiveHandle, outcome: &str) {
            assert_eq!(rows(handle), vec![]);
            assert_eq!(handle.inner.ledger.entry("a"), None);
            assert!(fx.overlay.entry("a").is_none());
            fx.assert_all_shown();
            assert_eq!(fx.audited(), entries(&[("archive", outcome)]));
            let line = &fx.audit()[0];
            assert_eq!(line["message_id"], "a");
            assert_eq!(line.get("new_message_id"), None);
        }

        #[tokio::test]
        async fn a_refused_move_restores_the_row_without_a_retry_or_a_check() {
            // (status, reply, audit, 403s and 401s by grant)
            let cases = [
                (
                    403,
                    Reason::NeedsPermission,
                    "permission",
                    (vec![7], vec![]),
                ),
                (
                    401,
                    Reason::SignInExpired,
                    "token_expired",
                    (vec![], vec![7]),
                ),
            ];
            for (status, reason, outcome, reported) in cases {
                let fx = Fx::new().await;
                fx.on_move("a", ResponseTemplate::new(status)).await;
                // Were it checked, this would claim the message had moved.
                fx.on_check("a", not_found()).await;
                let tokens = Arc::new(FakeTokens::of_grant(7));
                let handle = fx.service(&tokens).await;

                assert_eq!(archive(&handle, "a").await, not_ok(reason), "{status}");

                assert_failed(&fx, &handle, outcome);
                assert_eq!(tokens.refusals(), reported, "{status}");
                assert_eq!(fx.traffic().await, (1, 0), "{status}");
            }
        }

        #[tokio::test]
        async fn after_a_rejected_token_the_next_archive_asks_for_a_token_again() {
            let fx = Fx::new().await;
            fx.on_first_move("a", ResponseTemplate::new(401)).await;
            fx.on_move("a", moved_to("new-a")).await;
            let tokens = Arc::new(FakeTokens::of_grant(7));
            let handle = fx.service(&tokens).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::SignInExpired));
            assert_failed(&fx, &handle, "token_expired");
            assert_eq!(fx.traffic().await, (1, 0), "not retried");

            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(tokens.fetched.load(Ordering::SeqCst), 2);
            assert_eq!(tokens.refusals(), (vec![], vec![7]), "rejected once");
            assert_eq!(fx.traffic().await, (2, 0));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "token_expired"), ("archive", "ok")])
            );
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
        }

        #[tokio::test]
        async fn a_move_a_qa_daemon_refuses_itself_leaves_the_grant_alone() {
            let fx = Fx::new().await;
            let tokens = Arc::new(FakeTokens::granted());
            let handle = fx.service(&tokens).await;

            handle.inner.move_refused(MoveError::Forbidden, 0, true);
            assert!(tokens.lost.lock().unwrap().is_empty());

            handle.inner.move_refused(MoveError::Forbidden, 0, false);
            assert_eq!(*tokens.lost.lock().unwrap(), [0]);
        }

        #[tokio::test]
        async fn an_unreachable_graph_is_a_network_failure() {
            let fx = Fx::new().await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.client = Some(fx.client_at("http://127.0.0.1:1".into()).await);
            let handle = build(deps);

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Network));

            assert_failed(&fx, &handle, "network");
        }

        #[tokio::test]
        async fn a_move_unanswered_by_the_deadline_that_did_not_happen_is_a_network_failure() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_secs(30)))
                .await;
            // Answered slowly: only the time held back makes room for it.
            fx.on_check("a", still_there().set_delay(Duration::from_millis(500)))
                .await;
            let handle = fx.service_reserving(secs(4), secs(2)).await;
            let began = std::time::Instant::now();

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Network));

            let took = began.elapsed();
            assert!(took >= Duration::from_millis(2_400), "{took:?}");
            assert!(took < secs(4), "over the commit window: {took:?}");
            assert_failed(&fx, &handle, "network");
            assert_eq!(fx.traffic().await, (1, 1));
        }

        #[tokio::test]
        async fn a_move_unanswered_by_the_deadline_that_did_happen_is_a_success() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_secs(30)))
                .await;
            fx.on_check("a", not_found()).await;
            let handle = fx.service_reserving(secs(3), secs(1)).await;
            let began = std::time::Instant::now();

            assert_eq!(archive(&handle, "a").await, OK);

            assert!(began.elapsed() < secs(3), "{:?}", began.elapsed());
            assert_archived_unseen(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_token_that_cannot_be_had_fails_without_sending_anything() {
            let cases = [
                (
                    WriteTokenError::SignInExpired,
                    Reason::SignInExpired,
                    "token_expired",
                ),
                (WriteTokenError::Unavailable, Reason::Network, "network"),
                (
                    WriteTokenError::NotGranted,
                    Reason::NeedsPermission,
                    "permission",
                ),
            ];
            for (error, reason, outcome) in cases {
                let fx = Fx::new().await;
                fx.on_move("a", moved_to("new-a")).await;
                let tokens = Arc::new(FakeTokens {
                    error: Some(error),
                    ..FakeTokens::granted()
                });
                let handle = fx.service(&tokens).await;

                assert_eq!(archive(&handle, "a").await, not_ok(reason), "{error:?}");

                assert_failed(&fx, &handle, outcome);
                assert!(fx.requests().await.is_empty(), "{error:?}");
            }
        }

        #[tokio::test]
        async fn a_failed_archive_can_be_asked_for_again() {
            let fx = Fx::new().await;
            fx.on_first_move("a", ResponseTemplate::new(500)).await;
            fx.on_move("a", moved_to("new-a")).await;
            fx.on_check("a", still_there()).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::ServerError));
            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(fx.traffic().await, (2, 1));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "server"), ("archive", "ok")])
            );
        }

        // ── Throttling ──────────────────────────────────────────────────────

        fn throttled(retry_after: Option<u64>) -> ResponseTemplate {
            let answer = ResponseTemplate::new(429);
            match retry_after {
                Some(wait) => answer.insert_header("Retry-After", wait.to_string().as_str()),
                None => answer,
            }
        }

        #[tokio::test]
        async fn a_throttled_move_is_sent_again_after_retry_after_and_shows_no_failure() {
            let fx = Fx::new().await;
            fx.on_first_move("a", throttled(Some(1))).await;
            fx.on_move("a", moved_to("new-a")).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let began = std::time::Instant::now();

            let request = start(&handle, "a");
            wait_for_requests(&fx, 1).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            // Waiting: still hidden, still pending, nothing recorded.
            assert!(!request.is_finished());
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Pending)]);
            assert!(fx.audit().is_empty());

            assert_eq!(request.await.unwrap(), OK);
            assert!(began.elapsed() >= secs(1), "{:?}", began.elapsed());
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            assert_eq!(fx.audit()[0]["new_message_id"], "new-a");
            assert_eq!(fx.traffic().await, (2, 0));
        }

        #[tokio::test]
        async fn a_throttle_without_retry_after_is_sent_again_after_the_backoff() {
            let fx = Fx::new().await;
            fx.on_first_move("a", throttled(None)).await;
            fx.on_move("a", moved_to("new-a")).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let began = std::time::Instant::now();

            assert_eq!(archive(&handle, "a").await, OK);

            assert!(began.elapsed() >= secs(2), "{:?}", began.elapsed());
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
            assert_eq!(fx.traffic().await, (2, 0));
        }

        #[tokio::test]
        async fn a_throttle_that_outlasts_the_time_left_fails_as_throttled_at_once() {
            // (window, reserve, Retry-After): too long for the window, and short
            // enough for the window but not once the reserve is taken off.
            for (window, reserve, wait) in [(10, 2, 30), (10, 7, 3)] {
                let fx = Fx::new().await;
                fx.on_move("a", throttled(Some(wait))).await;
                let handle = fx.service_reserving(secs(window), secs(reserve)).await;
                let began = std::time::Instant::now();

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::Throttled),
                    "{wait}"
                );

                assert!(began.elapsed() < secs(2), "{:?}", began.elapsed());
                assert_failed(&fx, &handle, "throttled");
                assert_eq!(fx.traffic().await, (1, 0), "{wait}");
            }
        }

        #[tokio::test]
        async fn an_unclear_answer_to_a_retried_move_is_checked_and_not_sent_a_third_time() {
            let fx = Fx::new().await;
            fx.on_first_move("a", throttled(Some(0))).await;
            fx.on_move("a", ResponseTemplate::new(500)).await;
            fx.on_check("a", not_found()).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(fx.traffic().await, (2, 1));
            assert_eq!(fx.audited(), entries(&[("archive", "ok")]));
        }

        // ── Unclear results ─────────────────────────────────────────────────

        /// Every kind of answer that leaves it unknown whether the move happened.
        fn unclear_answers() -> Vec<(&'static str, ResponseTemplate)> {
            vec![
                ("500", ResponseTemplate::new(500)),
                ("502", ResponseTemplate::new(502)),
                ("503", ResponseTemplate::new(503)),
                (
                    "503 with Retry-After",
                    ResponseTemplate::new(503).insert_header("Retry-After", "1"),
                ),
                ("504", ResponseTemplate::new(504)),
                (
                    "unreadable success",
                    ResponseTemplate::new(201).set_body_string("not json"),
                ),
                (
                    "success without an id",
                    ResponseTemplate::new(201).set_body_json(json!({})),
                ),
            ]
        }

        #[tokio::test]
        async fn an_unclear_move_of_a_message_still_there_restores_the_row() {
            for (name, answer) in unclear_answers() {
                let fx = Fx::new().await;
                fx.on_move("a", answer).await;
                fx.on_check("a", still_there()).await;
                let tokens = Arc::new(FakeTokens::granted());
                let handle = fx.service(&tokens).await;

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::ServerError),
                    "{name}"
                );

                assert_failed(&fx, &handle, "server");
                assert_eq!(fx.traffic().await, (1, 1), "{name}: never resent");
                assert_eq!(fx.requests().await[1].1, "Bearer read-token");
                assert_eq!(tokens.refusals(), (vec![], vec![]), "{name}");
            }
        }

        #[tokio::test]
        async fn an_unclear_move_of_a_message_no_longer_there_is_a_success() {
            for (name, answer) in unclear_answers() {
                let fx = Fx::new().await;
                fx.on_move("a", answer).await;
                fx.on_check("a", not_found()).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

                assert_eq!(archive(&handle, "a").await, OK, "{name}");

                assert_archived_unseen(&fx, &handle).await;
                // And it is not moved again when asked again.
                assert_eq!(archive(&handle, "a").await, OK, "{name}");
                assert_eq!(fx.traffic().await, (1, 1), "{name}");
                assert_eq!(fx.audit().len(), 1, "{name}");
            }
        }

        /// Every way the check can fail to say where the message is, short of
        /// going unanswered.
        fn unusable_checks() -> Vec<(&'static str, ResponseTemplate)> {
            vec![
                ("403", ResponseTemplate::new(403)),
                ("429", ResponseTemplate::new(429)),
                ("500", ResponseTemplate::new(500)),
                ("503", ResponseTemplate::new(503)),
                ("404 naming the folder", not_found_as("ErrorFolderNotFound")),
                ("404 with no body", ResponseTemplate::new(404)),
            ]
        }

        #[tokio::test]
        async fn a_check_that_fails_restores_the_row_and_reports_unconfirmed() {
            for (name, check) in unusable_checks() {
                let fx = Fx::new().await;
                fx.on_move("a", ResponseTemplate::new(500)).await;
                fx.on_check("a", check).await;
                let tokens = Arc::new(FakeTokens::granted());
                let handle = fx.service(&tokens).await;

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::Unconfirmed),
                    "{name}"
                );

                assert_failed(&fx, &handle, "unconfirmed");
                assert_eq!(fx.traffic().await.0, 1, "{name}");
                // A failed read says nothing about the write grant.
                assert_eq!(tokens.refusals(), (vec![], vec![]), "{name}");
            }
        }

        #[tokio::test]
        async fn every_unclear_answer_with_a_failed_check_is_unconfirmed() {
            for (name, answer) in unclear_answers() {
                let fx = Fx::new().await;
                fx.on_move("a", answer).await;
                fx.on_check("a", ResponseTemplate::new(500)).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::Unconfirmed),
                    "{name}"
                );

                assert_failed(&fx, &handle, "unconfirmed");
                assert_eq!(fx.traffic().await, (1, 1), "{name}: never resent");
            }
        }

        #[tokio::test]
        async fn a_check_out_of_time_reports_unconfirmed_within_the_commit_window() {
            let cases = [
                ("500", ResponseTemplate::new(500)),
                ("unanswered", moved_to("new-a").set_delay(secs(30))),
                (
                    "unreadable success",
                    ResponseTemplate::new(201).set_body_string("not json"),
                ),
            ];
            for (name, answer) in cases {
                let fx = Fx::new().await;
                fx.on_move("a", answer).await;
                fx.on_check("a", not_found().set_delay(secs(30))).await;
                let handle = fx.service_reserving(secs(3), secs(1)).await;
                let began = std::time::Instant::now();

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::Unconfirmed),
                    "{name}"
                );

                let took = began.elapsed();
                assert!(took < secs(4), "{name}: {took:?}");
                assert_failed(&fx, &handle, "unconfirmed");
                assert_eq!(fx.traffic().await, (1, 1), "{name}");
            }
        }

        /// A Graph that takes a move and hangs up without answering, and answers
        /// any GET with `check_status`. Returns its base and the request lines.
        async fn hang_up_on_moves(check_status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
            hang_up_after(0, check_status).await
        }

        /// [`hang_up_on_moves`], but the first `answered` moves succeed, giving
        /// the id `arch-a`.
        async fn hang_up_after(
            answered: usize,
            check_status: u16,
        ) -> (String, Arc<Mutex<Vec<String>>>) {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            tokio::spawn(async move {
                let mut moves = 0;
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    // The whole request, so the client has certainly sent it.
                    loop {
                        let read = socket.read(&mut chunk).await.unwrap_or(0);
                        request.extend_from_slice(&chunk[..read]);
                        let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                        let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            body.len() >= length
                        });
                        if read == 0 || complete {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    let is_get = line.starts_with("GET ");
                    log.lock().unwrap().push(line);
                    moves += usize::from(!is_get);
                    if is_get || moves <= answered {
                        let (status, body) = if is_get && check_status == 404 {
                            (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#)
                        } else if is_get {
                            (check_status, r#"{"id":"a"}"#)
                        } else {
                            (201, r#"{"id":"arch-a"}"#)
                        };
                        let answer = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = socket.write_all(answer.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    }
                }
            });
            (base, seen)
        }

        #[tokio::test]
        async fn a_connection_lost_mid_move_is_checked_and_never_resent() {
            for check_status in [200, 404] {
                let fx = Fx::new().await;
                let (base, seen) = hang_up_on_moves(check_status).await;
                let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
                deps.client = Some(fx.client_at(base).await);
                let handle = build(deps);

                let answer = archive(&handle, "a").await;

                if check_status == 200 {
                    assert_eq!(answer, not_ok(Reason::Network));
                    assert_failed(&fx, &handle, "network");
                } else {
                    assert_eq!(answer, OK);
                    assert_archived_unseen(&fx, &handle).await;
                }
                let seen = seen.lock().unwrap().clone();
                assert_eq!(seen.len(), 2, "{check_status}: {seen:?}");
                assert!(seen[0].starts_with("POST /me/messages/a/move "), "{seen:?}");
                assert!(seen[1].starts_with("GET /me/messages/a?"), "{seen:?}");
            }
        }

        #[tokio::test]
        async fn the_check_asks_for_that_very_message_even_when_its_id_has_a_slash() {
            // A check of the wrong path would get a 404 and hide unmoved mail.
            let fx = Fx::new().await;
            let id = "AA/b+c=";
            let snapshot = MailboxSnapshot {
                unread_count: 1,
                items: vec![item(id)],
                ..inbox()
            };
            fx.overlay.apply(&snapshot, std::time::Instant::now());
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(500))
                .mount(&fx.server)
                .await;
            Mock::given(method("GET"))
                .respond_with(still_there())
                .mount(&fx.server)
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_eq!(archive(&handle, id).await, not_ok(Reason::ServerError));

            let sent = fx.requests().await;
            assert_eq!(sent.len(), 2);
            let moved = sent[0].0.strip_suffix("/move").unwrap();
            assert_eq!(sent[1].0, moved);
        }

        // ── A 404 on the move ───────────────────────────────────────────────

        fn not_found_as(code: &str) -> ResponseTemplate {
            ResponseTemplate::new(404)
                .set_body_json(json!({ "error": { "code": code, "message": "SECRET-SUBJECT" } }))
        }

        /// Hidden for good, recorded as gone, and never moved again.
        async fn assert_already_gone(fx: &Fx, handle: &ArchiveHandle) {
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
            assert!(handle.inner.ledger.entry("a").is_some(), "entry kept");
            assert!(
                rows(handle)
                    .iter()
                    .all(|(_, state)| *state != FredArchiveState::Pending),
                "nothing is left pending"
            );
            assert_ne!(
                fx.overlay.entry("a").map(|e| e.state),
                Some(EntryState::Pending)
            );
            assert_eq!(fx.audited(), entries(&[("archive", "gone")]));
            assert_eq!(fx.audit()[0].get("new_message_id"), None);

            assert_eq!(archive(handle, "a").await, OK, "a repeat is a no-op");
            assert_eq!(fx.traffic().await, (1, 1));
            assert_eq!(fx.audit().len(), 1);
        }

        #[tokio::test]
        async fn a_404_on_the_move_with_the_message_gone_hides_it_as_already_gone() {
            for code in ["ErrorItemNotFound", "ErrorFolderNotFound"] {
                let fx = Fx::new().await;
                fx.on_move("a", not_found_as(code)).await;
                fx.on_check("a", not_found()).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::AlreadyGone),
                    "{code}"
                );

                assert_already_gone(&fx, &handle).await;
            }
        }

        #[tokio::test]
        async fn a_404_on_the_move_with_the_message_still_there_means_no_archive_folder() {
            for code in ["ErrorItemNotFound", "ErrorFolderNotFound"] {
                let fx = Fx::new().await;
                fx.on_move("a", not_found_as(code)).await;
                fx.on_check("a", still_there()).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

                assert_eq!(
                    archive(&handle, "a").await,
                    not_ok(Reason::ServerError),
                    "{code}"
                );

                assert_failed(&fx, &handle, "no_archive_folder");
                assert_eq!(fx.traffic().await, (1, 1), "{code}");
            }
        }

        #[tokio::test]
        async fn a_404_that_names_the_item_is_unconfirmed_when_the_check_fails() {
            for check in [
                ResponseTemplate::new(500),
                still_there().set_delay(secs(30)),
                ResponseTemplate::new(404),
            ] {
                let fx = Fx::new().await;
                fx.on_move("a", not_found_as("ErrorItemNotFound")).await;
                fx.on_check("a", check).await;
                let handle = fx.service_reserving(secs(3), secs(1)).await;
                let began = std::time::Instant::now();

                assert_eq!(archive(&handle, "a").await, not_ok(Reason::Unconfirmed));

                assert!(began.elapsed() < secs(4), "{:?}", began.elapsed());
                assert_failed(&fx, &handle, "unconfirmed");
                assert_eq!(fx.traffic().await, (1, 1));
            }
        }

        #[tokio::test]
        async fn a_404_that_does_not_name_the_item_restores_the_row_when_the_check_fails() {
            for check in [
                ResponseTemplate::new(500),
                not_found().set_delay(secs(30)),
                not_found_as("ErrorFolderNotFound"),
            ] {
                let fx = Fx::new().await;
                fx.on_move("a", not_found_as("ErrorFolderNotFound")).await;
                fx.on_check("a", check).await;
                let handle = fx.service_reserving(secs(3), secs(1)).await;
                let began = std::time::Instant::now();

                assert_eq!(archive(&handle, "a").await, not_ok(Reason::ServerError));

                assert!(began.elapsed() < secs(4), "{:?}", began.elapsed());
                assert_failed(&fx, &handle, "no_archive_folder");
                assert_eq!(fx.traffic().await, (1, 1));
            }
        }

        /// Everything logged on this thread while the guard lives.
        fn capture_logs() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
            #[derive(Clone)]
            struct Sink(Arc<Mutex<Vec<u8>>>);
            impl std::io::Write for Sink {
                fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                    self.0.lock().unwrap().extend_from_slice(bytes);
                    Ok(bytes.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let sink = Sink(Arc::default());
            let written = sink.0.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || sink.clone())
                .finish();
            (written, tracing::subscriber::set_default(subscriber))
        }

        #[tokio::test]
        async fn a_404_body_is_never_logged_or_audited() {
            for check in [still_there(), not_found(), ResponseTemplate::new(500)] {
                let fx = Fx::new().await;
                fx.on_move("a", not_found_as("ErrorItemNotFound")).await;
                fx.on_check("a", check).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
                let (logs, _guard) = capture_logs();

                archive(&handle, "a").await;

                let logs = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
                assert!(!logs.contains("SECRET-SUBJECT"), "{logs}");
                assert!(!fx.audit()[0].to_string().contains("SECRET-SUBJECT"));
            }
        }

        // ── The deadline ────────────────────────────────────────────────────

        #[tokio::test]
        async fn a_token_arriving_after_the_deadline_sends_nothing() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let tokens = Arc::new(FakeTokens {
                delay: Duration::from_millis(1200),
                ..FakeTokens::granted()
            });
            let handle = fx.service_within(&tokens, Duration::from_millis(300)).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Network));
            assert_eq!(
                tokens.fetched.load(Ordering::SeqCst),
                0,
                "answered at the deadline, not when the token came"
            );
            assert_failed(&fx, &handle, "network");

            // The token fetch is left to finish (it may be saving a refresh),
            // and still nothing is sent.
            eventually("the token fetch to finish", || {
                tokens.fetched.load(Ordering::SeqCst) == 1
            })
            .await;
            tokio::time::sleep(GRACE).await;
            assert!(fx.requests().await.is_empty());
        }

        #[tokio::test]
        async fn a_move_still_queued_at_its_deadline_is_never_sent() {
            let fx = Fx::new().await;
            fx.on_move(
                "a",
                moved_to("new-a").set_delay(Duration::from_millis(1500)),
            )
            .await;
            fx.on_move("b", moved_to("new-b")).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.max_moves = 1;
            deps.timing.commit_window = Duration::from_secs(5);
            let handle = build(deps);

            let first = start(&handle, "a");
            wait_for_requests(&fx, 1).await;
            // Committed long enough ago to have half a second left.
            let second = handle.archive("b", now_ms() - 4_500).await;

            assert_eq!(second, not_ok(Reason::Network));
            assert!(!first.is_finished(), "it did not wait for the first move");
            assert_eq!(first.await.unwrap(), OK);
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "network"), ("archive", "ok")])
            );
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Archived)]);
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
        }

        // ── Undo ────────────────────────────────────────────────────────────

        const MOVING_BACK: FredArchiveState = FredArchiveState::MovingBack;
        const ARCHIVED: FredArchiveState = FredArchiveState::Archived;

        /// An unread message received `age_min` before the others' base time,
        /// with a sender and subject that must never be logged.
        fn letter(id: &str, age_min: i64) -> MailboxItem {
            MailboxItem {
                from: format!("SECRET-SENDER-{id}"),
                subject: format!("SECRET-SUBJECT-{id}"),
                received_at: chrono::DateTime::from_timestamp(1_790_000_000 - age_min * 60, 0),
                ..item(id)
            }
        }

        fn snapshot_of(items: Vec<MailboxItem>) -> MailboxSnapshot {
            MailboxSnapshot {
                unread_count: items.iter().filter(|i| !i.is_read).count(),
                items,
                ..inbox()
            }
        }

        /// `a` (newest), `b` and `c`, all unread.
        fn letters() -> MailboxSnapshot {
            snapshot_of(vec![letter("a", 1), letter("b", 2), letter("c", 3)])
        }

        /// [`letters`] as Graph lists them once `a` has left the Inbox.
        fn letters_without_a() -> MailboxSnapshot {
            snapshot_of(vec![letter("b", 2), letter("c", 3)])
        }

        /// The row ids and unread count the pane would show for a poll of `raw`.
        fn showing(fx: &Fx, raw: MailboxSnapshot) -> (Vec<String>, usize) {
            showing_at(fx, raw, std::time::Instant::now())
        }

        /// [`showing`] for a count read that began at `read_start`.
        fn showing_at(
            fx: &Fx,
            raw: MailboxSnapshot,
            read_start: std::time::Instant,
        ) -> (Vec<String>, usize) {
            let snap = fx.overlay.apply(&raw, read_start);
            (
                snap.items.into_iter().map(|i| i.id).collect(),
                snap.unread_count,
            )
        }

        fn view(ids: &[&str], unread: usize) -> (Vec<String>, usize) {
            (ids.iter().map(|i| (*i).to_owned()).collect(), unread)
        }

        /// A fixture whose pane has read [`letters`].
        async fn mailbox() -> Fx {
            let fx = Fx::new().await;
            let read_at = std::time::Instant::now() - Duration::from_secs(30);
            fx.overlay.apply(&letters(), read_at);
            fx
        }

        /// Graph moves `a` to the Archive as `arch-a`.
        async fn archive_answers(fx: &Fx) {
            fx.on_move("a", moved_to("arch-a")).await;
        }

        /// Graph moves `arch-a` back to the Inbox as `inbox-a`.
        async fn move_back_answers(fx: &Fx) {
            fx.on_move("arch-a", moved_to("inbox-a")).await;
        }

        async fn undo_at(handle: &ArchiveHandle, id: &str, requested: i64) -> FredArchiveOutcome {
            tokio::time::timeout(PATIENCE, handle.undo(id, requested))
                .await
                .expect("undo never answered")
        }

        async fn undo(handle: &ArchiveHandle, id: &str) -> FredArchiveOutcome {
            undo_at(handle, id, now_ms()).await
        }

        fn start_undo(
            handle: &ArchiveHandle,
            id: &str,
        ) -> tokio::task::JoinHandle<FredArchiveOutcome> {
            let (handle, id) = (handle.clone(), id.to_owned());
            tokio::spawn(async move { undo(&handle, &id).await })
        }

        async fn archived_a(fx: &Fx) -> ArchiveHandle {
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;
            handle
        }

        async fn paths(fx: &Fx) -> Vec<String> {
            fx.requests().await.into_iter().map(|r| r.0).collect()
        }

        /// The undo is refused: one audit entry, saying `outcome`, and no Graph
        /// call.
        async fn assert_refused(
            fx: &Fx,
            handle: &ArchiveHandle,
            id: &str,
            requested: i64,
            outcome: &str,
        ) {
            let (logged, sent) = (fx.audit().len(), fx.requests().await.len());
            assert_eq!(
                undo_at(handle, id, requested).await,
                not_ok(Reason::UndoNotAllowed),
                "{id}"
            );
            tokio::time::sleep(GRACE).await;
            let audit = fx.audit();
            assert_eq!(audit.len(), logged + 1, "{id}");
            assert_eq!(audit[logged]["action"], "refused");
            assert_eq!(audit[logged]["outcome"], outcome, "{id}");
            assert_eq!(audit[logged]["message_id"], id);
            assert_eq!(fx.requests().await.len(), sent, "{id}: nothing sent");
        }

        // ── Undo: moving back ───────────────────────────────────────────────

        #[tokio::test]
        async fn undo_moves_the_returned_id_back_to_the_inbox_with_the_write_token() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            let sent = fx.requests().await;
            assert_eq!(sent.len(), 2);
            assert_eq!(
                sent[1],
                (
                    "/me/messages/arch-a/move".to_owned(),
                    "Bearer fake-write-token".to_owned(),
                    json!({ "destinationId": "inbox" }),
                )
            );
        }

        #[tokio::test]
        async fn a_successful_undo_shows_the_row_under_its_new_id_audits_and_refreshes() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["inbox-a", "b", "c"], 3)
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            let line = &fx.audit()[1];
            assert_eq!(line["message_id"], "a");
            assert_eq!(line["new_message_id"], "inbox-a");
            eventually("the undo's refresh", || fx.refresh_runs() == 2).await;
        }

        #[tokio::test]
        async fn the_row_and_unread_count_return_while_the_move_back_is_unanswered() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_secs(2)),
            )
            .await;
            let handle = archived_a(&fx).await;
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));

            let request = start_undo(&handle, "a");
            wait_for_requests(&fx, 2).await;

            assert!(!request.is_finished());
            assert_eq!(rows(&handle), vec![row("a", MOVING_BACK)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["a", "b", "c"], 3));
            assert_eq!(fx.audit().len(), 1, "the undo has not ended");
            assert_eq!(fx.refresh_runs(), 1, "the move back is not confirmed");
            assert_eq!(request.await.unwrap(), OK);
        }

        #[tokio::test]
        async fn a_read_message_returns_as_read_without_raising_the_unread_count() {
            let fx = Fx::new().await;
            let read_a = MailboxItem {
                is_read: true,
                ..letter("a", 1)
            };
            let raw = snapshot_of(vec![letter("b", 2), letter("c", 3), read_a]);
            fx.overlay
                .apply(&raw, std::time::Instant::now() - Duration::from_secs(30));
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_secs(1)),
            )
            .await;
            let handle = archived_a(&fx).await;

            let request = start_undo(&handle, "a");
            wait_for_requests(&fx, 2).await;

            let snap = fx
                .overlay
                .apply(&letters_without_a(), std::time::Instant::now());
            assert_eq!(snap.unread_count, 2);
            assert!(snap.items.iter().any(|i| i.id == "a" && i.is_read));
            assert_eq!(request.await.unwrap(), OK);
        }

        #[tokio::test]
        async fn a_labelled_account_is_undone_by_native_id_and_reported_by_shown_id() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_secs(1)),
            )
            .await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.config.fred_accounts = toml::from_str::<toml::Table>(
                "[[fred_accounts]]\nlabel = \"work\"\nprovider = \"microsoft\"\n",
            )
            .unwrap()
            .remove("fred_accounts");
            let handle = build(deps);
            assert_eq!(archive(&handle, "work:a").await, OK);

            let request = start_undo(&handle, "work:a");
            wait_for_requests(&fx, 2).await;
            assert_eq!(rows(&handle), vec![row("work:a", MOVING_BACK)]);
            assert_eq!(request.await.unwrap(), OK);

            assert_eq!(paths(&fx).await[1], "/me/messages/arch-a/move");
            let line = &fx.audit()[1];
            assert_eq!(line["message_id"], "work:a");
            assert_eq!(line["new_message_id"], "work:inbox-a");
        }

        #[tokio::test]
        async fn an_accepted_undo_completes_even_when_it_takes_longer_than_the_window() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_millis(6_500)),
            )
            .await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(rows(&handle), vec![]);
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
        }

        #[tokio::test]
        async fn a_restored_message_can_be_archived_and_undone_again_before_any_poll() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            fx.on_move("inbox-a", moved_to("arch2-a")).await;
            fx.on_move("arch2-a", moved_to("inbox2-a")).await;
            let handle = archived_a(&fx).await;
            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(archive(&handle, "inbox-a").await, OK);
            assert_eq!(rows(&handle), vec![row("inbox-a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));

            assert_eq!(undo(&handle, "inbox-a").await, OK);
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                paths(&fx).await,
                ["a", "arch-a", "inbox-a", "arch2-a"].map(|id| format!("/me/messages/{id}/move"))
            );
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["inbox2-a", "b", "c"], 3)
            );
        }

        // ── Undo: the window ────────────────────────────────────────────────

        #[tokio::test]
        async fn undo_requested_exactly_five_seconds_after_the_commit_is_accepted() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let committed = now_ms();
            assert_eq!(handle.archive("a", committed).await, OK);

            assert_eq!(undo_at(&handle, "a", committed + 5_000).await, OK);
        }

        #[tokio::test]
        async fn undo_arriving_within_a_second_of_the_window_closing_is_accepted() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            // Arrives about 5.3 s after the commit.
            let committed = now_ms() - 5_300;
            assert_eq!(handle.archive("a", committed).await, OK);

            assert_eq!(undo_at(&handle, "a", committed + 4_900).await, OK);
        }

        #[tokio::test]
        async fn undo_requested_after_the_window_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let committed = now_ms();
            assert_eq!(handle.archive("a", committed).await, OK);

            assert_refused(&fx, &handle, "a", committed + 5_001, "undo_window_closed").await;
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
        }

        #[tokio::test]
        async fn undo_arriving_too_late_is_refused_whatever_time_the_client_claims() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let committed = now_ms() - 7_000;
            assert_eq!(handle.archive("a", committed).await, OK);

            assert_refused(&fx, &handle, "a", committed + 1_000, "undo_window_closed").await;
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
        }

        #[tokio::test]
        async fn undo_of_a_message_this_daemon_never_archived_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            let handle = archived_a(&fx).await;

            for id in ["b", "zzz", "arch-a"] {
                assert_refused(&fx, &handle, id, now_ms(), "undo_not_archived").await;
            }
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
        }

        #[tokio::test]
        async fn undo_of_an_id_that_is_not_the_microsoft_accounts_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.config.fred_accounts = toml::from_str::<toml::Table>(
                "[[fred_accounts]]\nlabel = \"work\"\nprovider = \"microsoft\"\n",
            )
            .unwrap()
            .remove("fred_accounts");
            let handle = build(deps);
            assert_eq!(archive(&handle, "work:a").await, OK);

            for id in ["home:a", "a"] {
                assert_refused(&fx, &handle, id, now_ms(), "undo_not_archived").await;
            }
            assert_eq!(rows(&handle), vec![row("work:a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
        }

        #[tokio::test]
        async fn undo_after_a_restart_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            drop(archived_a(&fx).await);
            let restarted = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_refused(&fx, &restarted, "a", now_ms(), "undo_not_archived").await;
        }

        #[tokio::test]
        async fn a_repeat_of_a_finished_undo_is_refused() {
            // Restored, found gone, and left in the Archive folder.
            let cases = [
                (moved_to("inbox-a"), OK),
                (not_found(), not_ok(Reason::AlreadyGone)),
                (ResponseTemplate::new(403), not_ok(Reason::InArchiveFolder)),
            ];
            for (answer, reply) in cases {
                let fx = mailbox().await;
                archive_answers(&fx).await;
                fx.on_move("arch-a", answer).await;
                let handle = archived_a(&fx).await;
                assert_eq!(undo(&handle, "a").await, reply);
                let (published, pane) = (rows(&handle), showing(&fx, letters_without_a()));

                assert_refused(&fx, &handle, "a", now_ms(), "undo_already_ended").await;

                assert_eq!(rows(&handle), published, "{reply:?}");
                assert_eq!(showing(&fx, letters_without_a()), pane, "{reply:?}");
            }
        }

        #[tokio::test]
        async fn a_second_undo_while_one_is_in_progress_is_a_silent_no_op() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_secs(2)),
            )
            .await;
            let handle = archived_a(&fx).await;
            let first = start_undo(&handle, "a");
            wait_for_requests(&fx, 2).await;

            assert_eq!(undo(&handle, "a").await, OK);
            assert_eq!(fx.audit().len(), 1, "no entry for the repeat");

            assert_eq!(first.await.unwrap(), OK);
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 2);
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
        }

        // ── Undo: before the archive is confirmed ───────────────────────────

        /// `id` was cancelled unsent: the row is back and only the undo is logged.
        fn assert_cancel_audit(line: &Value, id: &str) {
            assert_eq!(line["action"], "undo");
            assert_eq!(line["outcome"], "ok");
            assert_eq!(line["message_id"], id);
            assert_eq!(line.get("new_message_id"), None);
        }

        #[tokio::test]
        async fn undo_before_the_move_is_sent_cancels_it_without_any_graph_write() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            let tokens = Arc::new(FakeTokens {
                delay: Duration::from_millis(1500),
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;
            let request = start(&handle, "a");
            eventually("the archive to be accepted", || !rows(&handle).is_empty()).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(rows(&handle), vec![]);
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(fx.requests().await.is_empty());
            assert_eq!(fx.audit().len(), 1);
            assert_cancel_audit(&fx.audit()[0], "a");
            assert_eq!(fx.refresh_runs(), 0);
        }

        #[tokio::test]
        async fn undo_of_a_queued_move_cancels_it_and_it_is_never_sent() {
            let fx = mailbox().await;
            fx.on_move(
                "a",
                moved_to("arch-a").set_delay(Duration::from_millis(1500)),
            )
            .await;
            fx.on_move("b", moved_to("arch-b")).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.max_moves = 1;
            let handle = build(deps);
            let first = start(&handle, "a");
            wait_for_requests(&fx, 1).await;
            let second = start(&handle, "b");
            eventually("b to be accepted", || rows(&handle).len() == 2).await;

            assert_eq!(undo(&handle, "b").await, OK);

            assert_eq!(second.await.unwrap(), OK, "no failure notice");
            assert_eq!(first.await.unwrap(), OK);
            tokio::time::sleep(GRACE).await;
            assert_eq!(paths(&fx).await, vec!["/me/messages/a/move"]);
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(fx.audited(), entries(&[("undo", "ok"), ("archive", "ok")]));
            assert_cancel_audit(&fx.audit()[0], "b");
        }

        /// Archive `a` against a Graph that takes two seconds to give `answer`,
        /// and undo it while the move is out.
        async fn undo_in_flight(
            fx: &Fx,
            answer: ResponseTemplate,
        ) -> (
            ArchiveHandle,
            tokio::task::JoinHandle<FredArchiveOutcome>,
            tokio::task::JoinHandle<FredArchiveOutcome>,
        ) {
            fx.on_move("a", answer.set_delay(Duration::from_secs(2)))
                .await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let request = start(&handle, "a");
            wait_for_requests(fx, 1).await;
            let undoing = start_undo(&handle, "a");
            eventually("the undo to be accepted", || {
                rows(&handle) == vec![row("a", MOVING_BACK)]
            })
            .await;
            (handle, request, undoing)
        }

        #[tokio::test]
        async fn undo_while_the_move_is_in_flight_waits_then_moves_the_returned_id_back() {
            let fx = mailbox().await;
            move_back_answers(&fx).await;
            let (handle, request, undoing) = undo_in_flight(&fx, moved_to("arch-a")).await;

            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
            assert_eq!(undo(&handle, "a").await, OK, "a repeat is a no-op");
            assert_eq!(fx.requests().await.len(), 1, "waits for the archive");
            assert!(!undoing.is_finished());
            assert!(fx.audit().is_empty());

            assert_eq!(undoing.await.unwrap(), OK);
            assert_eq!(request.await.unwrap(), OK);
            assert_eq!(
                paths(&fx).await,
                ["a", "arch-a"].map(|id| format!("/me/messages/{id}/move"))
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            assert_eq!(fx.audit()[1]["new_message_id"], "inbox-a");
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["inbox-a", "b", "c"], 3)
            );
        }

        #[tokio::test]
        async fn an_archive_that_fails_under_a_waiting_undo_restores_the_row_without_a_notice() {
            let fx = mailbox().await;
            let (handle, request, undoing) = undo_in_flight(&fx, ResponseTemplate::new(400)).await;

            assert_eq!(undoing.await.unwrap(), OK);
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.traffic().await, (1, 0));
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(handle.inner.ledger.entry("a"), None);
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "server"), ("undo", "ok")])
            );
            assert_eq!(fx.refresh_runs(), 0);
        }

        #[tokio::test]
        async fn an_archive_404_under_a_waiting_undo_ends_as_already_gone() {
            let fx = mailbox().await;
            fx.on_check("a", not_found()).await;
            let (_handle, request, undoing) = undo_in_flight(&fx, not_found()).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::AlreadyGone));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.traffic().await, (1, 1));
            assert_eq!(showing(&fx, letters()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "gone"), ("undo", "undo_gone")])
            );
        }

        #[tokio::test]
        async fn an_unknown_new_id_under_a_waiting_undo_reports_in_archive_folder() {
            let fx = mailbox().await;
            fx.on_check("a", not_found()).await;
            let unreadable = ResponseTemplate::new(201).set_body_json(json!({}));
            let (_handle, request, undoing) = undo_in_flight(&fx, unreadable).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::InArchiveFolder));
            request.await.unwrap();

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.traffic().await, (1, 1));
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(showing(&fx, letters()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "undo_gave_up")])
            );
            assert_eq!(fx.audit()[0].get("new_message_id"), None);
        }

        // ── Undo: a failed move back ────────────────────────────────────────

        #[tokio::test]
        async fn a_move_back_404_ends_as_already_gone_with_the_row_hidden() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", not_found()).await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::AlreadyGone));

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 2);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "undo_gone")])
            );
            assert_eq!(fx.refresh_runs(), 1, "nothing moved back");
        }

        #[tokio::test]
        async fn a_refused_move_back_is_not_retried_and_leaves_the_message_in_the_archive_folder() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(403)).await;
            let handle = archived_a(&fx).await;
            let began = std::time::Instant::now();

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

            assert!(began.elapsed() < secs(2), "{:?}", began.elapsed());
            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 2, "no retry");
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "undo_gave_up")])
            );
            assert_eq!(fx.refresh_runs(), 1, "nothing moved back");
        }

        // ── Undo: trying again ──────────────────────────────────────────────

        /// `a` archived by a service that keeps trying an undo for `limit`.
        async fn archived_retrying(
            fx: &Fx,
            tokens: FakeTokens,
            limit: Duration,
            retry_base: Duration,
        ) -> ArchiveHandle {
            let mut deps = fx.deps(Arc::new(tokens)).await;
            deps.timing.undo_limit = limit;
            // The end of the limit that is kept for reading.
            deps.timing.check_reserve = Duration::from_millis(600);
            deps.timing.retry_base = retry_base;
            let handle = build(deps);
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;
            handle
        }

        /// The defaults for these tests: a short limit and a short first delay.
        async fn archived_quick(fx: &Fx) -> ArchiveHandle {
            let delay = Duration::from_millis(200);
            archived_retrying(fx, FakeTokens::granted(), secs(3), delay).await
        }

        /// The undo ran out of time: the row is hidden again and it is logged once.
        async fn assert_gave_up(fx: &Fx, handle: &ArchiveHandle) {
            tokio::time::sleep(GRACE).await;
            assert_eq!(rows(handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "undo_gave_up")])
            );
            assert_eq!(fx.refresh_runs(), 1, "nothing moved back");
        }

        /// How often the move of `arch-a` and the listing of the Inbox were asked.
        async fn move_backs_and_listings(fx: &Fx) -> (usize, usize) {
            let sent = paths(fx).await;
            let count = |p: &str| sent.iter().filter(|s| *s == p).count();
            (
                count("/me/messages/arch-a/move"),
                count("/me/mailFolders/inbox/messages"),
            )
        }

        /// A message as Graph lists it, received when [`letter`] `a` was.
        fn listed(id: &str, subject: &str, name: &str, address: &str) -> Value {
            let received = letter("a", 1).received_at.unwrap();
            json!({
                "id": id,
                "subject": subject,
                "receivedDateTime": received.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                "from": { "emailAddress": { "name": name, "address": address } },
            })
        }

        /// [`letter`] `a` as Graph lists it under `id`: a sender with no name.
        fn listed_a(id: &str) -> Value {
            listed(id, "SECRET-SUBJECT-a", "", "SECRET-SENDER-a")
        }

        fn listing(items: Vec<Value>) -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_json(json!({ "value": items }))
        }

        async fn on_listing(fx: &Fx, response: ResponseTemplate) {
            Mock::given(method("GET"))
                .and(path("/me/mailFolders/inbox/messages"))
                .respond_with(response)
                .mount(&fx.server)
                .await;
        }

        /// The move back fails with a 500 and `arch-a` is no longer there.
        async fn move_back_lost(fx: &Fx) {
            archive_answers(fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(500)).await;
            fx.on_check("arch-a", not_found()).await;
        }

        #[tokio::test]
        async fn a_move_back_failing_with_5xx_is_retried_with_growing_delays_until_the_limit() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(503)).await;
            fx.on_check("arch-a", still_there()).await;
            let delay = Duration::from_millis(500);
            let handle = archived_retrying(&fx, FakeTokens::granted(), secs(4), delay).await;
            let began = std::time::Instant::now();

            let request = start_undo(&handle, "a");
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert!(!request.is_finished());
            assert_eq!(rows(&handle), vec![row("a", MOVING_BACK)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["a", "b", "c"], 3));
            assert_eq!(fx.audit().len(), 1, "the undo has not ended");

            assert_eq!(request.await.unwrap(), not_ok(Reason::InArchiveFolder));

            let took = began.elapsed();
            assert!(took >= secs(2) && took < secs(6), "{took:?}");
            let (moves, _) = move_backs_and_listings(&fx).await;
            // A flat delay would fit about eight.
            assert!((3..=5).contains(&moves), "{moves} move backs");
            // Never sent again without first reading the message.
            let after_archive = &paths(&fx).await[1..];
            for pair in after_archive.windows(2) {
                assert!(
                    !pair.iter().all(|p| p.ends_with("/move")),
                    "{after_archive:?}"
                );
            }
            assert_gave_up(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_move_back_that_loses_the_connection_is_retried_until_the_limit() {
            let fx = mailbox().await;
            let (base, seen) = hang_up_after(1, 200).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.client = Some(fx.client_at(base).await);
            deps.timing.undo_limit = secs(3);
            deps.timing.check_reserve = Duration::from_millis(600);
            deps.timing.retry_base = Duration::from_millis(200);
            let handle = build(deps);
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

            let seen = seen.lock().unwrap().clone();
            let move_backs = seen
                .iter()
                .filter(|l| l.starts_with("POST /me/messages/arch-a/move "))
                .count();
            assert!(move_backs >= 2, "{seen:?}");
            assert_gave_up(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_throttled_move_back_is_sent_again_after_retry_after() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_first_move("arch-a", throttled(Some(1))).await;
            move_back_answers(&fx).await;
            let handle = archived_quick(&fx).await;
            let began = std::time::Instant::now();

            assert_eq!(undo(&handle, "a").await, OK);

            assert!(began.elapsed() >= secs(1), "{:?}", began.elapsed());
            // A throttle moved nothing, so there is nothing to check.
            assert_eq!(fx.traffic().await, (3, 0));
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
        }

        #[tokio::test]
        async fn a_token_that_cannot_be_refreshed_is_tried_again_until_it_can() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            // The archive's fetch works; the undo's first two do not.
            let tokens = FakeTokens {
                outage: 1..3,
                ..FakeTokens::granted()
            };
            let delay = Duration::from_millis(200);
            let handle = archived_retrying(&fx, tokens, secs(5), delay).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(fx.traffic().await, (2, 0), "nothing was sent meanwhile");
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
        }

        #[tokio::test]
        async fn a_move_back_that_happened_despite_a_5xx_is_found_and_restored_under_its_new_id() {
            let fx = Fx::new().await;
            let a = MailboxItem {
                from: "SECRET-NAME <secret@example.com>".into(),
                ..letter("a", 1)
            };
            let raw = snapshot_of(vec![a, letter("b", 2), letter("c", 3)]);
            fx.overlay
                .apply(&raw, std::time::Instant::now() - Duration::from_secs(30));
            move_back_lost(&fx).await;
            let ours = listed(
                "found-a",
                "SECRET-SUBJECT-a",
                "SECRET-NAME",
                "secret@example.com",
            );
            let other = listed("other", "Another", "SECRET-NAME", "secret@example.com");
            // The Inbox does not list it at once.
            Mock::given(method("GET"))
                .and(path("/me/mailFolders/inbox/messages"))
                .respond_with(listing(vec![]))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&fx.server)
                .await;
            on_listing(&fx, listing(vec![other, ours])).await;
            let handle = archived_quick(&fx).await;
            let (logs, _guard) = capture_logs();

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(move_backs_and_listings(&fx).await, (1, 2));
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["found-a", "b", "c"], 3)
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            assert_eq!(fx.audit()[1]["new_message_id"], "found-a");
            eventually("the undo's refresh", || fx.refresh_runs() == 2).await;

            for request in fx.server.received_requests().await.unwrap() {
                let url = request.url.to_string();
                assert!(!url.contains("SECRET"), "{url}");
            }
            let logs = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
            assert!(!logs.contains("SECRET"), "{logs}");
        }

        #[tokio::test]
        async fn a_look_alike_already_in_the_inbox_is_not_taken_for_the_moved_message() {
            let fx = mailbox().await;
            let twin = MailboxItem {
                id: "twin".into(),
                ..letter("a", 1)
            };
            let read_at = std::time::Instant::now() - Duration::from_secs(20);
            fx.overlay.apply(
                &snapshot_of(vec![letter("a", 1), twin, letter("b", 2), letter("c", 3)]),
                read_at,
            );
            move_back_lost(&fx).await;
            on_listing(&fx, listing(vec![listed_a("twin"), listed_a("found-a")])).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(fx.audit()[1]["new_message_id"], "found-a");
        }

        #[tokio::test]
        async fn the_inbox_is_searched_by_the_received_second_only() {
            let fx = mailbox().await;
            move_back_lost(&fx).await;
            on_listing(&fx, listing(vec![listed_a("found-a")])).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            let received = letter("a", 1).received_at.unwrap();
            let second = |at: chrono::DateTime<chrono::Utc>| at.format("%Y-%m-%dT%H:%M:%SZ");
            let expected = format!(
                "$filter=receivedDateTime%20ge%20{}%20and%20receivedDateTime%20lt%20{}\
                 &$select=id,from,subject,receivedDateTime&$top=50",
                second(received),
                second(received + chrono::Duration::seconds(1)),
            );
            let sent = fx.server.received_requests().await.unwrap();
            let searches: Vec<_> = sent
                .iter()
                .filter(|r| r.url.path() == "/me/mailFolders/inbox/messages")
                .map(|r| r.url.query().unwrap_or_default())
                .collect();
            assert_eq!(searches, [expected.as_str()]);
        }

        /// The undo ended in doubt: nothing is published or kept, it is logged
        /// once, and `a` is shown though the Inbox does not list it, until a
        /// count read has caught up. From then on the pane is the Inbox as
        /// listed.
        async fn assert_undo_unconfirmed(fx: &Fx, handle: &ArchiveHandle) {
            tokio::time::sleep(GRACE).await;
            assert_eq!(rows(handle), vec![]);
            assert_eq!(handle.inner.ledger.entry("a"), None);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "unconfirmed")])
            );
            let (mut ids, unread) = showing(fx, letters_without_a());
            ids.sort();
            assert_eq!((ids, unread), view(&["a", "b", "c"], 3));
            let later = std::time::Instant::now() + secs(3);
            assert_eq!(
                showing_at(fx, letters_without_a(), later),
                view(&["b", "c"], 2)
            );
        }

        #[tokio::test]
        async fn a_message_in_neither_place_is_looked_for_until_the_limit_then_unconfirmed() {
            let fx = mailbox().await;
            move_back_lost(&fx).await;
            on_listing(&fx, listing(vec![])).await;
            let handle = archived_quick(&fx).await;
            let began = std::time::Instant::now();

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            // An empty listing proves nothing.
            let took = began.elapsed();
            assert!(took >= Duration::from_millis(2_800), "{took:?}");
            assert!(took < secs(5), "{took:?}");
            let (moves, listings) = move_backs_and_listings(&fx).await;
            assert_eq!(moves, 1);
            assert!(listings >= 2, "{listings}");
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_message_the_inbox_lists_only_on_a_later_look_is_restored() {
            let fx = mailbox().await;
            move_back_lost(&fx).await;
            Mock::given(method("GET"))
                .and(path("/me/mailFolders/inbox/messages"))
                .respond_with(listing(vec![]))
                .up_to_n_times(2)
                .with_priority(1)
                .mount(&fx.server)
                .await;
            on_listing(&fx, listing(vec![listed_a("found-a")])).await;
            let delay = Duration::from_millis(200);
            let handle = archived_retrying(&fx, FakeTokens::granted(), secs(5), delay).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(move_backs_and_listings(&fx).await, (1, 3));
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["found-a", "b", "c"], 3)
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            assert_eq!(fx.audit()[1]["new_message_id"], "found-a");
        }

        #[tokio::test]
        async fn two_possible_matches_are_checked_until_the_limit_without_choosing_or_resending() {
            let fx = mailbox().await;
            move_back_lost(&fx).await;
            on_listing(&fx, listing(vec![listed_a("one"), listed_a("two")])).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            let (moves, listings) = move_backs_and_listings(&fx).await;
            assert_eq!(moves, 1);
            assert!(listings >= 2, "{listings}");
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_move_back_is_never_resent_while_the_message_cannot_be_read() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(500)).await;
            fx.on_check("arch-a", ResponseTemplate::new(500)).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            let (moves, checks) = fx.traffic().await;
            assert_eq!(moves, 2, "the archive and one move back");
            assert!(checks >= 2, "read again: {checks}");
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_move_back_that_nothing_can_settle_is_unconfirmed_at_the_limit() {
            let cases = [
                ("the read is never answered", unanswered_check(), None),
                (
                    "a 404 that does not name the message",
                    ResponseTemplate::new(404),
                    None,
                ),
                (
                    "the Inbox cannot be listed",
                    not_found(),
                    Some(ResponseTemplate::new(500)),
                ),
            ];
            for (name, check, listed) in cases {
                let fx = mailbox().await;
                archive_answers(&fx).await;
                fx.on_move("arch-a", ResponseTemplate::new(500)).await;
                fx.on_check("arch-a", check).await;
                if let Some(response) = listed {
                    on_listing(&fx, response).await;
                }
                let handle = archived_quick(&fx).await;
                let began = std::time::Instant::now();

                assert_eq!(
                    undo(&handle, "a").await,
                    not_ok(Reason::Unconfirmed),
                    "{name}"
                );

                let took = began.elapsed();
                assert!(took >= Duration::from_millis(2_800), "{name}: {took:?}");
                assert!(took < secs(5), "{name}: {took:?}");
                assert_eq!(move_backs_and_listings(&fx).await.0, 1, "{name}");
                assert_undo_unconfirmed(&fx, &handle).await;
            }
        }

        #[tokio::test]
        async fn a_message_with_no_received_time_that_left_the_archive_is_unconfirmed() {
            // There is nothing to search the Inbox by.
            let fx = Fx::new().await;
            let a = MailboxItem {
                received_at: None,
                ..letter("a", 1)
            };
            let read_at = std::time::Instant::now() - Duration::from_secs(30);
            fx.overlay.apply(
                &snapshot_of(vec![a, letter("b", 2), letter("c", 3)]),
                read_at,
            );
            move_back_lost(&fx).await;
            on_listing(&fx, listing(vec![listed_a("found-a")])).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            assert_eq!(move_backs_and_listings(&fx).await, (1, 0));
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_lost_move_back_that_cannot_be_read_back_is_unconfirmed() {
            let fx = mailbox().await;
            let (base, seen) = hang_up_after(1, 500).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.client = Some(fx.client_at(base).await);
            deps.timing.undo_limit = secs(3);
            deps.timing.check_reserve = Duration::from_millis(600);
            deps.timing.retry_base = Duration::from_millis(200);
            let handle = build(deps);
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            let seen = seen.lock().unwrap().clone();
            let move_backs = seen
                .iter()
                .filter(|l| l.starts_with("POST /me/messages/arch-a/move "))
                .count();
            assert_eq!(move_backs, 1, "{seen:?}");
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_message_whose_undo_was_unconfirmed_can_be_archived_again() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(500)).await;
            fx.on_check("arch-a", ResponseTemplate::new(500)).await;
            let handle = archived_quick(&fx).await;
            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));

            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(
                move_paths(&fx).await,
                ["a", "arch-a", "a"].map(|id| format!("/me/messages/{id}/move"))
            );
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[
                    ("archive", "ok"),
                    ("undo", "unconfirmed"),
                    ("archive", "ok")
                ])
            );
        }

        #[tokio::test]
        async fn the_limit_runs_from_acceptance_and_a_move_back_cut_off_is_unconfirmed() {
            let fx = mailbox().await;
            fx.on_move("arch-a", moved_to("inbox-a").set_delay(secs(30)))
                .await;
            // Not yet moved is not the same as never going to move.
            fx.on_check("arch-a", still_there()).await;
            fx.on_move(
                "a",
                moved_to("arch-a").set_delay(Duration::from_millis(1500)),
            )
            .await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.undo_limit = secs(3);
            deps.timing.check_reserve = Duration::from_millis(600);
            let handle = build(deps);
            let request = start(&handle, "a");
            wait_for_requests(&fx, 1).await;
            let began = std::time::Instant::now();

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unconfirmed));

            // The wait for the archive counts: not 1.5 s and then 3 s more.
            let took = began.elapsed();
            assert!(took >= Duration::from_millis(2_200), "{took:?}");
            assert!(took < Duration::from_millis(4_200), "{took:?}");
            assert_eq!(request.await.unwrap(), OK);
            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_undo_unconfirmed(&fx, &handle).await;
        }

        #[tokio::test]
        async fn a_move_back_cut_off_in_flight_is_restored_when_the_inbox_shows_it() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", moved_to("inbox-a").set_delay(secs(30)))
                .await;
            fx.on_check("arch-a", not_found()).await;
            on_listing(&fx, listing(vec![listed_a("found-a")])).await;
            let handle = archived_quick(&fx).await;

            assert_eq!(undo(&handle, "a").await, OK);

            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["found-a", "b", "c"], 3)
            );
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            assert_eq!(fx.audit()[1]["new_message_id"], "found-a");
        }

        #[tokio::test]
        async fn nothing_is_sent_in_the_time_kept_for_reading() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            // Sent again after two seconds, this would succeed.
            fx.on_first_move("arch-a", throttled(Some(2))).await;
            move_back_answers(&fx).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.undo_limit = secs(3);
            deps.timing.check_reserve = Duration::from_millis(1500);
            let handle = build(deps);
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_gave_up(&fx, &handle).await;
        }

        #[tokio::test]
        async fn an_undo_that_never_gets_a_move_slot_gives_up_with_nothing_sent() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let mut deps = fx.deps(Arc::new(FakeTokens::granted())).await;
            deps.timing.max_moves = 1;
            let handle = build(deps);
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;
            // Another job's.
            let slot = handle.inner.permits.acquire().await.unwrap();
            // Nothing is left to do on a socket: production's limit can pass at once.
            tokio::time::pause();
            let began = Instant::now();

            let reply = tokio::time::timeout(secs(120), handle.undo("a", now_ms()))
                .await
                .expect("undo never answered");

            let took = began.elapsed();
            tokio::time::resume();
            assert_eq!(reply, not_ok(Reason::InArchiveFolder));
            assert!(took >= secs(27) && took <= secs(31), "{took:?}");
            drop(slot);
            assert_gave_up(&fx, &handle).await;
            assert_eq!(move_paths(&fx).await, ["/me/messages/a/move"]);
        }

        #[tokio::test]
        async fn a_refused_move_back_is_reported_with_the_grant_that_sent_it() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(403)).await;
            let tokens = Arc::new(FakeTokens::of_grant(1));
            let handle = fx.service(&tokens).await;
            assert_eq!(archive(&handle, "a").await, OK);
            eventually("the archive's refresh", || fx.refresh_runs() == 1).await;
            // Consented to again since the archive.
            tokens.generation.store(2, Ordering::SeqCst);

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

            assert_eq!(tokens.refusals(), (vec![2], vec![]));
            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_gave_up(&fx, &handle).await;
        }

        // ── Undo: privacy ───────────────────────────────────────────────────

        #[tokio::test]
        async fn undo_audit_entries_never_carry_a_subject_or_sender() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = archived_a(&fx).await;
            assert_eq!(undo(&handle, "a").await, OK);
            assert_eq!(undo(&handle, "a").await, not_ok(Reason::UndoNotAllowed));

            let log = std::fs::read_to_string(fx.log_path()).unwrap();
            assert_eq!(log.lines().count(), 3);
            assert!(!log.contains("SECRET"), "{log}");
        }

        // ── Undo: an archive that ends in doubt ─────────────────────────────

        /// A move Graph takes and does not answer in time.
        fn unanswered_move() -> ResponseTemplate {
            moved_to("arch-a").set_delay(secs(30))
        }

        /// A check that does not answer in time.
        fn unanswered_check() -> ResponseTemplate {
            still_there().set_delay(secs(30))
        }

        /// A move is given three seconds, then two to find out what happened.
        async fn quick_service(fx: &Fx) -> ArchiveHandle {
            fx.service_reserving(secs(5), secs(2)).await
        }

        /// Archive `a` on `handle`, and undo it once Graph has the move and
        /// before the archive has ended: (archive, undo).
        async fn undo_before_the_archive_ends(
            fx: &Fx,
            handle: &ArchiveHandle,
        ) -> (
            tokio::task::JoinHandle<FredArchiveOutcome>,
            tokio::task::JoinHandle<FredArchiveOutcome>,
        ) {
            let request = start(handle, "a");
            wait_for_requests(fx, 1).await;
            let undoing = start_undo(handle, "a");
            eventually("the undo to be accepted", || {
                rows(handle) == vec![row("a", MOVING_BACK)]
            })
            .await;
            (request, undoing)
        }

        /// The paths of the moves Graph has had, in order.
        async fn move_paths(fx: &Fx) -> Vec<String> {
            let mut sent = paths(fx).await;
            sent.retain(|p| p.ends_with("/move"));
            sent
        }

        /// Only the one move of `a` is ever sent, with `checks` checks, these
        /// audit entries, and no new id in any of them.
        async fn assert_one_move_of_a(fx: &Fx, checks: usize, audit: &[(&str, &str)]) {
            tokio::time::sleep(GRACE).await;
            assert_eq!(move_paths(fx).await, ["/me/messages/a/move"]);
            assert_eq!(fx.traffic().await, (1, checks));
            assert_eq!(fx.audited(), entries(audit));
            for line in fx.audit() {
                assert_eq!(line["message_id"], "a");
                assert_eq!(line.get("new_message_id"), None, "{line}");
            }
        }

        /// `a` is left in the Archive folder under an unknown id: published as
        /// archived and hidden, even from a poll that still lists it.
        fn assert_left_in_archive(fx: &Fx, handle: &ArchiveHandle) {
            assert_eq!(rows(handle), vec![row("a", ARCHIVED)]);
            let entry = handle.inner.ledger.entry("a").unwrap();
            assert_eq!(entry.phase, LedgerPhase::LeftInArchive);
            assert_eq!(entry.new_id, None);
            assert_eq!(showing(fx, letters_without_a()), view(&["b", "c"], 2));
            assert_eq!(showing(fx, letters()), view(&["b", "c"], 2));
        }

        /// An undo waits on an archive that ends in doubt: the undo says it
        /// cannot be confirmed, the row is back, no move back is sent, and the
        /// archive is recorded as `archive_outcome`.
        async fn assert_waiting_undo_is_unconfirmed(
            answer: ResponseTemplate,
            check: ResponseTemplate,
            archive_outcome: &str,
        ) {
            let fx = mailbox().await;
            fx.on_move("a", answer).await;
            fx.on_check("a", check).await;
            let handle = quick_service(&fx).await;
            let (request, undoing) = undo_before_the_archive_ends(&fx, &handle).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::Unconfirmed));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            assert_one_move_of_a(
                &fx,
                1,
                &[("archive", archive_outcome), ("undo", "unconfirmed")],
            )
            .await;
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(handle.inner.ledger.entry("a"), None);
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
        }

        // A message still there may yet be moved: the move was only unanswered.
        #[tokio::test]
        async fn a_timed_out_move_found_still_there_leaves_the_waiting_undo_unconfirmed() {
            assert_waiting_undo_is_unconfirmed(unanswered_move(), still_there(), "network").await;
        }

        #[tokio::test]
        async fn a_5xx_move_found_still_there_leaves_the_waiting_undo_unconfirmed() {
            let failed = ResponseTemplate::new(500).set_delay(secs(1));
            assert_waiting_undo_is_unconfirmed(failed, still_there(), "server").await;
        }

        #[tokio::test]
        async fn a_timed_out_move_found_to_have_happened_leaves_the_waiting_undo_in_archive() {
            let fx = mailbox().await;
            fx.on_move("a", unanswered_move()).await;
            fx.on_check("a", not_found()).await;
            let handle = quick_service(&fx).await;
            let (request, undoing) = undo_before_the_archive_ends(&fx, &handle).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::InArchiveFolder));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            assert_one_move_of_a(&fx, 1, &[("archive", "ok"), ("undo", "undo_gave_up")]).await;
            assert_left_in_archive(&fx, &handle);
        }

        #[tokio::test]
        async fn an_undo_is_told_unconfirmed_when_the_check_of_a_timed_out_move_is_unanswered() {
            assert_waiting_undo_is_unconfirmed(
                unanswered_move(),
                unanswered_check(),
                "unconfirmed",
            )
            .await;
        }

        #[tokio::test]
        async fn an_undo_is_told_unconfirmed_when_the_check_of_a_timed_out_move_fails() {
            assert_waiting_undo_is_unconfirmed(
                unanswered_move(),
                ResponseTemplate::new(500),
                "unconfirmed",
            )
            .await;
        }

        #[tokio::test]
        async fn an_undo_is_told_unconfirmed_when_the_check_of_a_5xx_move_is_unanswered() {
            let failed = ResponseTemplate::new(500).set_delay(secs(1));
            assert_waiting_undo_is_unconfirmed(failed, unanswered_check(), "unconfirmed").await;
        }

        #[tokio::test]
        async fn an_undo_is_told_unconfirmed_when_the_check_after_a_404_fails() {
            for check in [ResponseTemplate::new(500), unanswered_check()] {
                let gone = not_found().set_delay(secs(1));
                assert_waiting_undo_is_unconfirmed(gone, check, "unconfirmed").await;
            }
        }

        #[tokio::test]
        async fn an_undo_arriving_during_the_check_is_accepted_and_settled_by_its_answer() {
            // (move, check, undo's reply, audit, published, pane)
            let cases = [
                (
                    ResponseTemplate::new(500),
                    not_found(),
                    Reason::InArchiveFolder,
                    [("archive", "ok"), ("undo", "undo_gave_up")],
                    vec![row("a", ARCHIVED)],
                    view(&["b", "c"], 2),
                ),
                (
                    ResponseTemplate::new(500),
                    still_there(),
                    Reason::Unconfirmed,
                    [("archive", "server"), ("undo", "unconfirmed")],
                    vec![],
                    view(&["a", "b", "c"], 3),
                ),
                (
                    not_found(),
                    not_found(),
                    Reason::AlreadyGone,
                    [("archive", "gone"), ("undo", "undo_gone")],
                    vec![],
                    view(&["b", "c"], 2),
                ),
            ];
            for (answer, check, reason, audit, published, pane) in cases {
                let fx = mailbox().await;
                fx.on_move("a", answer).await;
                fx.on_check("a", check.set_delay(secs(1))).await;
                let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
                let request = start(&handle, "a");
                // The move, and its check.
                wait_for_requests(&fx, 2).await;

                assert_eq!(undo(&handle, "a").await, not_ok(reason), "{reason:?}");
                assert_eq!(request.await.unwrap(), OK, "no failure notice");

                assert_one_move_of_a(&fx, 1, &audit).await;
                assert_eq!(rows(&handle), published, "{reason:?}");
                assert_eq!(showing(&fx, letters()), pane, "{reason:?}");
            }
        }

        #[tokio::test]
        async fn a_waiting_undo_of_a_move_confirmed_without_an_id_sends_no_move_back() {
            let fx = mailbox().await;
            fx.on_check("a", not_found()).await;
            let (handle, request, undoing) = undo_in_flight(&fx, ResponseTemplate::new(500)).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::InArchiveFolder));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            assert_one_move_of_a(&fx, 1, &[("archive", "ok"), ("undo", "undo_gave_up")]).await;
            assert_left_in_archive(&fx, &handle);
        }

        #[tokio::test]
        async fn undo_after_an_archive_with_an_unknown_id_gives_up_without_asking_graph() {
            let fx = mailbox().await;
            fx.on_move("a", ResponseTemplate::new(500)).await;
            fx.on_check("a", not_found()).await;
            let handle = archived_a(&fx).await;
            assert_eq!(fx.requests().await.len(), 2, "the move and its check");

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

            // An "undo" entry, not a "refused" one: the window was still open.
            assert_one_move_of_a(&fx, 1, &[("archive", "ok"), ("undo", "undo_gave_up")]).await;
            assert_left_in_archive(&fx, &handle);
            assert_refused(&fx, &handle, "a", now_ms(), "undo_already_ended").await;
            assert_left_in_archive(&fx, &handle);
        }

        #[tokio::test]
        async fn a_late_undo_after_an_archive_with_an_unknown_id_is_refused() {
            let fx = mailbox().await;
            fx.on_move("a", ResponseTemplate::new(500)).await;
            fx.on_check("a", not_found()).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let committed = now_ms();
            assert_eq!(handle.archive("a", committed).await, OK);

            assert_refused(&fx, &handle, "a", committed + 5_001, "undo_window_closed").await;

            assert_eq!(move_paths(&fx).await, ["/me/messages/a/move"]);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("refused", "undo_window_closed")])
            );
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
        }

        // ── Undo: during a throttle ─────────────────────────────────────────

        #[tokio::test]
        async fn undo_during_a_throttle_wait_stops_the_move_being_sent_again() {
            let fx = mailbox().await;
            fx.on_first_move("a", throttled(Some(1))).await;
            // A wrong resend would succeed, and be moved back.
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let (request, undoing) = undo_before_the_archive_ends(&fx, &handle).await;

            assert_eq!(undoing.await.unwrap(), OK);
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            assert_one_move_of_a(&fx, 0, &[("archive", "throttled"), ("undo", "ok")]).await;
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
        }

        // ── A repeat archive of a message that is gone ──────────────────────

        /// Asking again to archive a message found to be gone does nothing.
        async fn assert_repeat_archive_is_a_no_op(fx: &Fx, handle: &ArchiveHandle) {
            let (audit, sent) = (fx.audit(), paths(fx).await);
            assert_eq!(rows(handle), vec![]);

            assert_eq!(archive(handle, "a").await, OK);

            tokio::time::sleep(GRACE).await;
            assert_eq!(paths(fx).await, sent, "nothing more sent");
            assert_eq!(fx.audit(), audit, "nothing more recorded");
            assert_eq!(rows(handle), vec![]);
            assert_eq!(showing(fx, letters_without_a()), view(&["b", "c"], 2));
        }

        #[tokio::test]
        async fn archiving_again_after_an_undo_found_the_message_gone_is_a_no_op() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", not_found()).await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::AlreadyGone));

            tokio::time::sleep(GRACE).await;
            assert_eq!(
                move_paths(&fx).await,
                ["a", "arch-a"].map(|id| format!("/me/messages/{id}/move"))
            );
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "undo_gone")])
            );
            assert_eq!(fx.audit()[0]["new_message_id"], "arch-a");
            assert_eq!(fx.audit()[1].get("new_message_id"), None);
            assert_repeat_archive_is_a_no_op(&fx, &handle).await;
        }

        #[tokio::test]
        async fn archiving_again_after_a_404_under_a_waiting_undo_is_a_no_op() {
            let fx = mailbox().await;
            fx.on_check("a", not_found()).await;
            let (handle, request, undoing) = undo_in_flight(&fx, not_found()).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::AlreadyGone));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            assert_one_move_of_a(&fx, 1, &[("archive", "gone"), ("undo", "undo_gone")]).await;
            assert_repeat_archive_is_a_no_op(&fx, &handle).await;
        }

        // ── A job that dies ─────────────────────────────────────────────────

        /// Neither the ledger nor the overlay has `a` still under way.
        fn assert_not_under_way(fx: &Fx, handle: &ArchiveHandle) {
            let phase = handle.inner.ledger.entry("a").map(|e| e.phase);
            assert!(
                !matches!(phase, Some(LedgerPhase::Pending | LedgerPhase::MovingBack)),
                "{phase:?}"
            );
            let state = fx.overlay.entry("a").map(|e| e.state);
            assert!(
                !matches!(state, Some(EntryState::Pending | EntryState::MovingBack)),
                "{state:?}"
            );
        }

        #[tokio::test]
        async fn an_archive_job_dying_with_nothing_sent_restores_the_row_to_be_asked_again() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a")).await;
            let tokens = Arc::new(FakeTokens {
                dies_asking: Some(0),
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Unknown));

            assert_failed(&fx, &handle, "job_failed");
            assert!(fx.requests().await.is_empty());

            assert_eq!(archive(&handle, "a").await, OK);
            assert_eq!(move_paths(&fx).await, ["/me/messages/a/move"]);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "job_failed"), ("archive", "ok")])
            );
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            assert_eq!(fx.pane(), (vec!["b".into(), "c".into()], 2));
        }

        #[tokio::test]
        async fn an_archive_job_dying_after_its_move_was_sent_restores_the_row_as_unconfirmed() {
            let fx = Fx::new().await;
            fx.on_move("a", ResponseTemplate::new(403)).await;
            let tokens = Arc::new(FakeTokens {
                dies_on_lost: true,
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Unknown));

            assert_failed(&fx, &handle, "unconfirmed");
            assert_eq!(fx.traffic().await, (1, 0));
        }

        #[tokio::test]
        async fn an_archive_job_dying_under_a_waiting_undo_tells_it_unconfirmed() {
            let fx = mailbox().await;
            fx.on_move("a", ResponseTemplate::new(403).set_delay(secs(1)))
                .await;
            let tokens = Arc::new(FakeTokens {
                dies_on_lost: true,
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;
            let (request, undoing) = undo_before_the_archive_ends(&fx, &handle).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::Unconfirmed));
            assert_eq!(request.await.unwrap(), not_ok(Reason::Unknown));

            assert_one_move_of_a(
                &fx,
                0,
                &[("archive", "unconfirmed"), ("undo", "unconfirmed")],
            )
            .await;
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(handle.inner.ledger.entry("a"), None);
            assert_not_under_way(&fx, &handle);
            assert_eq!(showing(&fx, letters()), view(&["a", "b", "c"], 3));
        }

        #[tokio::test]
        async fn an_undo_job_dying_before_its_move_back_is_sent_leaves_the_message_archived() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            // The archive asks first, then the undo.
            let tokens = Arc::new(FakeTokens {
                dies_asking: Some(1),
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;
            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unknown));

            assert_eq!(move_paths(&fx).await, ["/me/messages/a/move"]);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "ok"), ("undo", "job_failed")])
            );
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
            let phase = handle.inner.ledger.entry("a").map(|e| e.phase);
            assert_eq!(phase, Some(LedgerPhase::LeftInArchive));
            assert_not_under_way(&fx, &handle);
            assert_eq!(showing(&fx, letters_without_a()), view(&["b", "c"], 2));
            assert_refused(&fx, &handle, "a", now_ms(), "undo_already_ended").await;
        }

        #[tokio::test]
        async fn an_undo_job_dying_after_its_move_back_was_sent_restores_the_row_as_unconfirmed() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(403)).await;
            let tokens = Arc::new(FakeTokens {
                dies_on_lost: true,
                ..FakeTokens::granted()
            });
            let handle = fx.service(&tokens).await;
            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::Unknown));

            assert_eq!(move_backs_and_listings(&fx).await, (1, 0));
            assert_not_under_way(&fx, &handle);
            assert_undo_unconfirmed(&fx, &handle).await;
            assert_refused(&fx, &handle, "a", now_ms(), "undo_not_archived").await;
        }

        #[tokio::test]
        async fn an_undo_whose_archive_can_no_longer_report_is_told_unconfirmed() {
            let fx = mailbox().await;
            move_back_answers(&fx).await;
            let (handle, request, undoing) = undo_in_flight(&fx, moved_to("arch-a")).await;

            drop(
                handle
                    .inner
                    .ledger
                    .lock()
                    .get_mut("a")
                    .unwrap()
                    .waiting
                    .take(),
            );

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::Unconfirmed));
            assert_eq!(request.await.unwrap(), OK);
            tokio::time::sleep(GRACE).await;
            assert_eq!(move_paths(&fx).await, ["/me/messages/a/move"]);
            let mut audit = fx.audited();
            audit.sort();
            assert_eq!(
                audit,
                entries(&[("archive", "ok"), ("undo", "unconfirmed")])
            );
            assert_not_under_way(&fx, &handle);
            // Whatever is published, the pane agrees with it: no row is hidden
            // without saying so.
            let shown = showing(&fx, letters()).0.contains(&"a".to_owned());
            assert_eq!(shown, rows(&handle).is_empty(), "{:?}", rows(&handle));
        }

        // ── OK means accepted ───────────────────────────────────────────────

        #[tokio::test]
        async fn a_duplicate_stays_ok_when_the_first_archive_then_fails() {
            let fx = Fx::new().await;
            fx.on_move("a", ResponseTemplate::new(500).set_delay(secs(1)))
                .await;
            fx.on_check("a", still_there()).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;
            let first = start(&handle, "a");
            wait_for_requests(&fx, 1).await;

            assert_eq!(archive(&handle, "a").await, OK);
            assert!(!first.is_finished(), "a duplicate does not wait");
            assert_eq!(rows(&handle), vec![row("a", FredArchiveState::Pending)]);

            assert_eq!(first.await.unwrap(), not_ok(Reason::ServerError));
            assert_failed(&fx, &handle, "server");
            assert_eq!(fx.traffic().await, (1, 1));
        }

        #[tokio::test]
        async fn a_second_undo_stays_ok_when_the_first_is_then_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(403).set_delay(secs(1)))
                .await;
            let handle = archived_a(&fx).await;
            let first = start_undo(&handle, "a");
            wait_for_requests(&fx, 2).await;

            assert_eq!(undo(&handle, "a").await, OK);
            assert!(!first.is_finished(), "a repeat does not wait");

            assert_eq!(first.await.unwrap(), not_ok(Reason::InArchiveFolder));
            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_gave_up(&fx, &handle).await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn two_undos_at_once_move_the_message_back_once() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move(
                "arch-a",
                moved_to("inbox-a").set_delay(Duration::from_millis(300)),
            )
            .await;
            let handle = archived_a(&fx).await;

            let (first, second) = (start_undo(&handle, "a"), start_undo(&handle, "a"));
            assert_eq!(first.await.unwrap(), OK);
            assert_eq!(second.await.unwrap(), OK);

            tokio::time::sleep(GRACE).await;
            assert_eq!(move_backs_and_listings(&fx).await.0, 1);
            assert_eq!(fx.audited(), entries(&[("archive", "ok"), ("undo", "ok")]));
            assert_eq!(rows(&handle), vec![]);
            assert_eq!(
                showing(&fx, letters_without_a()),
                view(&["inbox-a", "b", "c"], 3)
            );
        }
    }
}
