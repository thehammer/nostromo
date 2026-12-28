//! Archiving Fred mail: the ledger of messages being archived, the decision to
//! accept, refuse or call duplicate a request, and the service that carries an
//! accepted one out (one move to Archive, one audit entry, published state),
//! and undoes it (one move back to the Inbox).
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
use crate::data::fred_mailbox_native::{shared_graph_client, UnavailableGraph};
use crate::data::fred_statusline::StatuslineRefresher;
use crate::data::fred_write_consent::{
    fred_write_consent_service, FredArchiveConsentStatus, FredWriteConsent, WriteTokenError,
};
use crate::data::graph_client::{GraphClient, MoveDestination, MoveError, WriteToken};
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
}

impl Default for ArchiveTiming {
    fn default() -> Self {
        Self {
            commit_window: Duration::from_secs(10),
            forget_after: Duration::from_secs(30 * 60),
            max_moves: 2,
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
    /// Undone too late: the message no longer exists.
    Gone,
    /// The undo failed: the message is still in the Archive folder.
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
    pub phase: LedgerPhase,
    /// When it was archived, or its undo ended.
    finished_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveDecision {
    Accepted,
    /// Already pending or archived.
    Duplicate,
    Refused(FredArchiveReason),
}

struct Slot {
    entry: LedgerEntry,
    /// An undo waiting for the archive in flight to end.
    waiting: Option<oneshot::Sender<ArchiveEnd>>,
}

type Entries = HashMap<String, Slot>;

/// How an archive move ended.
#[derive(Debug)]
enum ArchiveEnd {
    /// In the Archive folder, under this id.
    Moved(String),
    /// Still in the Inbox.
    NotMoved,
    /// No longer in the Inbox.
    Gone,
    /// Moved, but Graph's reply did not say to which id.
    IdUnknown,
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
    Refused,
    InProgress,
    /// Nothing had been sent, so nothing has to move.
    Cancelled,
    Accepted(u64, UndoFrom),
}

/// Where an accepted undo gets the Archive folder id from.
enum UndoFrom {
    Archived(String),
    InFlight(oneshot::Receiver<ArchiveEnd>),
}

/// How a move back ended.
enum MovedBack<'a> {
    Restored(&'a str),
    Gone,
    LeftInArchive,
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
        let Some(native) = self.native_id(shown_id) else {
            return UndoDecision::Refused;
        };
        let mut entries = self.lock();
        let Some(slot) = entries.get_mut(native) else {
            return UndoDecision::Refused;
        };
        let entry = &slot.entry;
        match entry.phase {
            LedgerPhase::MovingBack => return UndoDecision::InProgress,
            LedgerPhase::Pending | LedgerPhase::Archived => {}
            _ => return UndoDecision::Refused,
        }
        if requested_at_ms.saturating_sub(entry.committed_at_ms) > UNDO_WINDOW_MS
            || now_ms.saturating_sub(entry.committed_at_ms) > UNDO_WINDOW_MS + UNDO_GRACE_MS
        {
            return UndoDecision::Refused;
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
            (_, None) => return UndoDecision::Refused,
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

    /// `Pending` -> `Archived` under `new_id`, here and in the overlay. False if
    /// there is no pending entry.
    pub fn archived(&self, native_id: &str, new_id: &str) -> bool {
        let Some(entry) = self
            .entry(native_id)
            .filter(|e| e.phase == LedgerPhase::Pending)
        else {
            return false;
        };
        let end = ArchiveEnd::Moved(new_id.to_owned());
        self.archive_ended(native_id, entry.serial, end);
        true
    }

    /// Record that the move is about to be sent. False, so nothing may be
    /// sent, if the entry was cancelled or its deadline has passed.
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

    /// Settle the entry, here and in the overlay, once its archive move has
    /// ended. A move that failed drops the entry, so the row and count return,
    /// unless an undo is waiting and the message is not in the Inbox.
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
                    entry.phase = LedgerPhase::Archived;
                    entry.finished_at = Some(Instant::now());
                    self.overlay.archived(native_id, new_id, now);
                }
            }
            ArchiveEnd::Gone if waiting.is_some() => {
                entry.phase = LedgerPhase::Gone;
                entry.finished_at = Some(Instant::now());
                self.overlay.gone(native_id, now);
            }
            ArchiveEnd::IdUnknown if waiting.is_some() => {
                entry.phase = LedgerPhase::LeftInArchive;
                entry.finished_at = Some(Instant::now());
                self.overlay.move_back_failed(native_id, now);
            }
            ArchiveEnd::NotMoved | ArchiveEnd::Gone | ArchiveEnd::IdUnknown => {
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

    /// Settle an entry whose move back has ended.
    fn moved_back(&self, native_id: &str, serial: u64, end: MovedBack<'_>) {
        let mut entries = self.lock();
        let Some(slot) = entries
            .get_mut(native_id)
            .filter(|s| s.entry.serial == serial && s.entry.phase == LedgerPhase::MovingBack)
        else {
            return;
        };
        let entry = &mut slot.entry;
        let now = std::time::Instant::now();
        entry.finished_at = Some(Instant::now());
        match end {
            MovedBack::Restored(inbox_id) => {
                entry.phase = LedgerPhase::Restored;
                entry.restored_id = Some(inbox_id.to_owned());
                self.overlay.restored(native_id, inbox_id, now);
            }
            MovedBack::Gone => {
                entry.phase = LedgerPhase::Gone;
                self.overlay.gone(native_id, now);
            }
            MovedBack::LeftInArchive => {
                entry.phase = LedgerPhase::LeftInArchive;
                self.overlay.move_back_failed(native_id, now);
            }
        }
        self.publish(&entries);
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
    async fn write_token(&self) -> Result<WriteToken, WriteTokenError>;
    /// Graph refused a move for lack of permission.
    fn permission_lost(&self);
}

#[async_trait::async_trait]
impl WriteTokens for FredWriteConsent {
    fn has_grant(&self) -> bool {
        self.subscribe().borrow().status == FredArchiveConsentStatus::Granted
    }

    async fn write_token(&self) -> Result<WriteToken, WriteTokenError> {
        FredWriteConsent::write_token(self).await
    }

    fn permission_lost(&self) {
        FredWriteConsent::permission_lost(self);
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

    async fn write_token(&self) -> Result<WriteToken, WriteTokenError> {
        match fred_write_consent_service() {
            Some(service) => service.write_token().await,
            None => Err(WriteTokenError::NotGranted),
        }
    }

    fn permission_lost(&self) {
        if let Some(service) = fred_write_consent_service() {
            service.permission_lost();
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

    /// Send the one move for an accepted entry, all within its deadline.
    /// Returns the new id.
    async fn send_move(&self, entry: &LedgerEntry) -> Result<String, Failure> {
        let ready = async {
            let permit = self
                .permits
                .acquire()
                .await
                .map_err(|_| Failure::TimedOut)?;
            let (client, token) = self.ready().await?;
            Ok::<_, Failure>((permit, client, token))
        };
        let (_permit, client, token) = tokio::time::timeout_at(entry.deadline, ready)
            .await
            .map_err(|_| Failure::TimedOut)??;
        let native = entry.original_id.as_str();
        if !self.ledger.mark_sent(native, entry.serial) {
            return Err(Failure::TimedOut);
        }
        let limit = entry.deadline.saturating_duration_since(Instant::now());
        client
            .move_message(&token, native, MoveDestination::Archive, limit)
            .await
            .map(|moved| moved.id)
            .map_err(Failure::Move)
    }

    /// Move `archive_id` back to the Inbox. Returns the new id. An accepted
    /// undo is not held to any window: its limit starts when its turn comes.
    async fn send_move_back(&self, archive_id: &str) -> Result<String, Failure> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| Failure::TimedOut)?;
        let deadline = Instant::now() + self.timing.commit_window;
        let (client, token) = tokio::time::timeout_at(deadline, self.ready())
            .await
            .map_err(|_| Failure::TimedOut)??;
        let limit = deadline.saturating_duration_since(Instant::now());
        client
            .move_message(&token, archive_id, MoveDestination::Inbox, limit)
            .await
            .map(|moved| moved.id)
            .map_err(Failure::Move)
    }

    /// What a move needs: the client and a write token.
    async fn ready(&self) -> Result<(&GraphClient, WriteToken), Failure> {
        let client = self.client().await?;
        // A task of its own: giving up at the deadline must not cut off a
        // refresh before the new grant is saved.
        let tokens = self.tokens.clone();
        let token = tokio::spawn(async move { tokens.write_token().await })
            .await
            .map_err(|_| Failure::Token(WriteTokenError::Unavailable))?
            .map_err(Failure::Token)?;
        Ok((client, token))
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

    /// Log a failed move, and drop the grant if Microsoft refused it.
    fn note_failure(&self, failure: Failure) -> (FredArchiveReason, ArchiveOutcome) {
        let (reason, outcome) = failure.classify();
        // Never the error's text: it can carry a URL or response body.
        warn!(?outcome, "archive move failed");
        // A QA daemon's own refusal must not cost the user the grant.
        if matches!(failure, Failure::Move(MoveError::Forbidden))
            && self
                .client
                .get()
                .is_some_and(|c| !c.refuses_moves_locally())
        {
            self.tokens.permission_lost();
        }
        (reason, outcome)
    }

    /// Carry out an accepted move and settle its entry.
    async fn run_move(self: Arc<Self>, shown: String, entry: LedgerEntry) -> FredArchiveOutcome {
        let (end, failure) = match self.send_move(&entry).await {
            Ok(new_id) => (ArchiveEnd::Moved(new_id), None),
            Err(failure) => {
                let end = match failure {
                    Failure::Move(MoveError::Gone) => ArchiveEnd::Gone,
                    Failure::Move(MoveError::UnreadableReply) => ArchiveEnd::IdUnknown,
                    _ => ArchiveEnd::NotMoved,
                };
                (end, Some(failure))
            }
        };
        let new_id = match &end {
            ArchiveEnd::Moved(id) => self.ledger.shown_id(id),
            _ => None,
        };
        let id_unknown = matches!(end, ArchiveEnd::IdUnknown);
        let settled = self
            .ledger
            .archive_ended(&entry.original_id, entry.serial, end);
        // Undone before anything was sent: no archive took place.
        if matches!(settled, Settled::Cancelled) {
            return OK;
        }
        self.expire_later();
        let undone = matches!(settled, Settled::Undo(..));
        let (reply, outcome) = match failure {
            // With an undo waiting, an unreadable reply still means it moved.
            Some(failure) if !(undone && id_unknown) => {
                let (reason, outcome) = self.note_failure(failure);
                // The undo reports what became of the message.
                (if undone { OK } else { not_ok(reason) }, outcome)
            }
            _ => (OK, ArchiveOutcome::Ok),
        };
        let moved = new_id.is_some();
        self.audit(ArchiveAction::Archive, outcome, &shown, new_id);
        if moved {
            self.statusline.request();
        }
        // Told last, so the archive's audit entry precedes the undo's.
        if let Settled::Undo(waiting, end) = settled {
            let _ = waiting.send(end);
        }
        reply
    }

    /// Carry out an accepted undo, writing its one audit entry.
    async fn run_undo(
        self: Arc<Self>,
        shown: String,
        native: String,
        serial: u64,
        from: UndoFrom,
    ) -> FredArchiveOutcome {
        let audit = |outcome, new_id| self.audit(ArchiveAction::Undo, outcome, &shown, new_id);
        let archive_id = match from {
            UndoFrom::Archived(id) => id,
            UndoFrom::InFlight(end) => match end.await {
                Ok(ArchiveEnd::Moved(id)) => id,
                // It never left the Inbox.
                Ok(ArchiveEnd::NotMoved) => {
                    audit(ArchiveOutcome::Ok, None);
                    return OK;
                }
                Ok(ArchiveEnd::Gone) => {
                    audit(ArchiveOutcome::UndoGone, None);
                    return not_ok(FredArchiveReason::AlreadyGone);
                }
                Ok(ArchiveEnd::IdUnknown) | Err(_) => {
                    audit(ArchiveOutcome::UndoGaveUp, None);
                    return not_ok(FredArchiveReason::InArchiveFolder);
                }
            },
        };
        // The one place a move back's result is handled.
        let result = self.send_move_back(&archive_id).await;
        let (end, outcome, new_id, reply) = match &result {
            Ok(inbox_id) => (
                MovedBack::Restored(inbox_id),
                ArchiveOutcome::Ok,
                self.ledger.shown_id(inbox_id),
                OK,
            ),
            Err(failure) => {
                self.note_failure(*failure);
                if matches!(failure, Failure::Move(MoveError::Gone)) {
                    (
                        MovedBack::Gone,
                        ArchiveOutcome::UndoGone,
                        None,
                        not_ok(FredArchiveReason::AlreadyGone),
                    )
                } else {
                    (
                        MovedBack::LeftInArchive,
                        ArchiveOutcome::UndoGaveUp,
                        self.ledger.shown_id(&archive_id),
                        not_ok(FredArchiveReason::InArchiveFolder),
                    )
                }
            }
        };
        self.ledger.moved_back(&native, serial, end);
        self.expire_later();
        audit(outcome, new_id);
        if result.is_ok() {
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
}

/// Wait for a job run in a task of its own, so a client going away cannot
/// cancel it.
async fn detached(
    job: impl std::future::Future<Output = FredArchiveOutcome> + Send + 'static,
) -> FredArchiveOutcome {
    tokio::spawn(job).await.unwrap_or_else(|_| {
        error!("archive job did not finish");
        not_ok(FredArchiveReason::Unknown)
    })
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
            Ok(entry) => detached(inner.clone().run_move(message_id.to_owned(), entry)).await,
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
            UndoDecision::Refused => {
                inner.audit(
                    ArchiveAction::Refused,
                    ArchiveOutcome::UndoWindowClosed,
                    message_id,
                    None,
                );
                not_ok(FredArchiveReason::UndoNotAllowed)
            }
            UndoDecision::InProgress => OK,
            UndoDecision::Cancelled => {
                inner.audit(ArchiveAction::Undo, ArchiveOutcome::Ok, message_id, None);
                OK
            }
            UndoDecision::Accepted(serial, from) => {
                let Some(native) = inner.ledger.native_id(message_id) else {
                    return not_ok(FredArchiveReason::NotMicrosoft);
                };
                let job =
                    inner
                        .clone()
                        .run_undo(message_id.to_owned(), native.to_owned(), serial, from);
                detached(job).await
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
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        use crate::data::graph_client::GraphOptions;
        use FredArchiveReason as Reason;

        /// Generous: only reached when the behaviour is broken.
        const PATIENCE: Duration = Duration::from_secs(20);
        /// How long to watch for something that must not happen.
        const GRACE: Duration = Duration::from_millis(500);

        const WRITE_SCOPE: &str = "Mail.ReadWrite Mail.Read Calendars.Read";

        /// A write grant whose token fetch can be slow or fail.
        struct FakeTokens {
            granted: bool,
            delay: Duration,
            error: Option<WriteTokenError>,
            fetched: AtomicUsize,
            lost: AtomicUsize,
        }

        impl FakeTokens {
            fn granted() -> Self {
                Self {
                    granted: true,
                    delay: Duration::ZERO,
                    error: None,
                    fetched: AtomicUsize::new(0),
                    lost: AtomicUsize::new(0),
                }
            }
        }

        #[async_trait::async_trait]
        impl WriteTokens for FakeTokens {
            fn has_grant(&self) -> bool {
                self.granted
            }

            async fn write_token(&self) -> Result<WriteToken, WriteTokenError> {
                tokio::time::sleep(self.delay).await;
                self.fetched.fetch_add(1, Ordering::SeqCst);
                match self.error {
                    Some(error) => Err(error),
                    None => {
                        Ok(WriteToken::from_grant("fake-write-token".into(), WRITE_SCOPE).unwrap())
                    }
                }
            }

            fn permission_lost(&self) {
                self.lost.fetch_add(1, Ordering::SeqCst);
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
                Fx {
                    server: MockServer::start().await,
                    dir: TempDir::new().unwrap(),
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
                build(deps)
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
            assert_eq!(timing.max_moves, 2);
            assert_eq!(timing.forget_after, Duration::from_secs(30 * 60));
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

        /// The row and count are back, nothing is published, and there is the
        /// one audit entry.
        fn assert_failed(fx: &Fx, handle: &ArchiveHandle, outcome: &str) {
            assert_eq!(rows(handle), vec![]);
            assert!(fx.overlay.entry("a").is_none());
            fx.assert_all_shown();
            assert_eq!(fx.audited(), entries(&[("archive", outcome)]));
            let line = &fx.audit()[0];
            assert_eq!(line["message_id"], "a");
            assert_eq!(line.get("new_message_id"), None);
        }

        #[tokio::test]
        async fn each_graph_failure_restores_the_row_and_names_the_reason() {
            let not_found = || {
                ResponseTemplate::new(404)
                    .set_body_json(json!({ "error": { "code": "ErrorItemNotFound" } }))
            };
            let cases = [
                (403, Reason::NeedsPermission, "permission", 1),
                (429, Reason::Throttled, "throttled", 0),
                (500, Reason::ServerError, "server", 0),
                (503, Reason::ServerError, "server", 0),
                (401, Reason::SignInExpired, "token_expired", 0),
                (404, Reason::AlreadyGone, "gone", 0),
            ];
            for (status, reason, outcome, lost) in cases {
                let fx = Fx::new().await;
                let answer = match status {
                    404 => not_found(),
                    _ => ResponseTemplate::new(status),
                };
                fx.on_move("a", answer).await;
                let tokens = Arc::new(FakeTokens::granted());
                let handle = fx.service(&tokens).await;

                assert_eq!(archive(&handle, "a").await, not_ok(reason), "{status}");

                assert_failed(&fx, &handle, outcome);
                assert_eq!(tokens.lost.load(Ordering::SeqCst), lost, "{status}");
                assert_eq!(fx.requests().await.len(), 1, "{status}: no retry");
            }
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
        async fn a_move_unanswered_by_the_deadline_is_a_network_failure() {
            let fx = Fx::new().await;
            fx.on_move("a", moved_to("new-a").set_delay(Duration::from_secs(30)))
                .await;
            let tokens = Arc::new(FakeTokens::granted());
            let handle = fx.service_within(&tokens, Duration::from_secs(1)).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::Network));

            assert_failed(&fx, &handle, "network");
            assert_eq!(fx.requests().await.len(), 1);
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
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(500))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&fx.server)
                .await;
            fx.on_move("a", moved_to("new-a")).await;
            let handle = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_eq!(archive(&handle, "a").await, not_ok(Reason::ServerError));
            assert_eq!(archive(&handle, "a").await, OK);

            assert_eq!(fx.requests().await.len(), 2);
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "server"), ("archive", "ok")])
            );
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
            let snap = fx.overlay.apply(&raw, std::time::Instant::now());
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

        fn item_not_found() -> ResponseTemplate {
            ResponseTemplate::new(404)
                .set_body_json(json!({ "error": { "code": "ErrorItemNotFound" } }))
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

        /// The undo is refused: one audit entry and no Graph call.
        async fn assert_refused(fx: &Fx, handle: &ArchiveHandle, id: &str, requested: i64) {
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
            assert_eq!(audit[logged]["outcome"], "undo_window_closed");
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

            assert_refused(&fx, &handle, "a", committed + 5_001).await;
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

            assert_refused(&fx, &handle, "a", committed + 1_000).await;
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
        }

        #[tokio::test]
        async fn undo_of_a_message_this_daemon_never_archived_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            let handle = archived_a(&fx).await;

            for id in ["b", "zzz", "arch-a"] {
                assert_refused(&fx, &handle, id, now_ms()).await;
            }
            assert_eq!(rows(&handle), vec![row("a", ARCHIVED)]);
        }

        #[tokio::test]
        async fn undo_after_a_restart_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            drop(archived_a(&fx).await);
            let restarted = fx.service(&Arc::new(FakeTokens::granted())).await;

            assert_refused(&fx, &restarted, "a", now_ms()).await;
        }

        #[tokio::test]
        async fn a_repeat_of_a_finished_undo_is_refused() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            move_back_answers(&fx).await;
            let handle = archived_a(&fx).await;
            assert_eq!(undo(&handle, "a").await, OK);

            assert_refused(&fx, &handle, "a", now_ms()).await;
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
            let (handle, request, undoing) = undo_in_flight(&fx, ResponseTemplate::new(500)).await;

            assert_eq!(undoing.await.unwrap(), OK);
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
            assert_eq!(rows(&handle), vec![]);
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
            let (_handle, request, undoing) = undo_in_flight(&fx, item_not_found()).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::AlreadyGone));
            assert_eq!(request.await.unwrap(), OK, "no failure notice");

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
            assert_eq!(showing(&fx, letters()), view(&["b", "c"], 2));
            assert_eq!(
                fx.audited(),
                entries(&[("archive", "gone"), ("undo", "undo_gone")])
            );
        }

        #[tokio::test]
        async fn an_unknown_new_id_under_a_waiting_undo_reports_in_archive_folder() {
            let fx = mailbox().await;
            let unreadable = ResponseTemplate::new(201).set_body_json(json!({}));
            let (_handle, request, undoing) = undo_in_flight(&fx, unreadable).await;

            assert_eq!(undoing.await.unwrap(), not_ok(Reason::InArchiveFolder));
            request.await.unwrap();

            tokio::time::sleep(GRACE).await;
            assert_eq!(fx.requests().await.len(), 1);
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
            fx.on_move("arch-a", item_not_found()).await;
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
        async fn any_other_move_back_failure_leaves_the_message_in_the_archive_folder() {
            let fx = mailbox().await;
            archive_answers(&fx).await;
            fx.on_move("arch-a", ResponseTemplate::new(500)).await;
            let handle = archived_a(&fx).await;

            assert_eq!(undo(&handle, "a").await, not_ok(Reason::InArchiveFolder));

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
    }
}
